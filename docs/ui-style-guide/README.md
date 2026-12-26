# Kylver UI style guide

Use this guide when designing, implementing or reviewing Kylver UI. The measurements come from [Strata at `f1e0c737`](https://github.com/wmfeht/kylver-de/blob/e6a6e72afded730e911aa01d71b8d449c48ffd22/docs/proposals/ui/strata/captures.md). Treat them as examples; use Kylver’s own tokens and the user’s settings.

**Start with the task.** Can someone find the current value, see what they can change and recover from a mistake? Check the [surface examples](#kylver-surfaces) first, then use the [review checklist](#review-checklist).

- [Shape and spacing](#shape-and-spacing) · [Information density](#information-density) · [Alignment](#horizontal-and-vertical-alignment) · [Type and icons](#type-and-icons) · [Color and contrast](#color-and-contrast)
- [Settings](#settings) · [Collections and search](#collections-and-search) · [Menus and dialogs](#menus-and-dialogs)
- [Feedback and motion](#feedback-and-motion) · [Kylver surfaces](#kylver-surfaces) · [Anti-patterns](#visual-anti-patterns) · [Review checklist](#review-checklist)

## Shape and spacing

| General · 60% | General · 0% |
| --- | --- |
| ![General · 60%](./examples/general-tokyo-night-60.webp) | ![General · 0%](./examples/general-tokyo-night-0.webp) |

**Compare at 100%.** These two Strata examples keep JetBrains Mono, spacing and content fixed. The rail selection, search field and perimeter change curvature while their bounds stay fixed.

### One multiplier for the whole surface

Strata and [KylverLook](../../crates/kylver-kit/src/look.rs) share these logical radii. Scale once by normalized roundness and round to hundredths. In Kylver, cap the painted radius at half the shorter edge.

| Role | Base / 100% | 60% | 0% | Intended use in Kylver |
| --- | ---: | ---: | ---: | --- |
| xs | 3 | 1.8 | 0 | Keycap, small interior mark |
| sm | 5 | 3 | 0 | Small action, close control |
| md | 6 | 3.6 | 0 | Toolbar button, ordinary control |
| lg | 9 | 5.4 | 0 | Menu shell, confirmation, anchored panel |
| xl | 14 | 8.4 | 0 | Settings shell, large floating surface |

Strata allows 0–200% in steps of 10, defaulting to 60% (0% on Omarchy). Kylver's [default](../../data/themes/default.toml) is `roundness = 1.0` (100%). Compare `0.6` or integer `60` with `0` without overriding user preferences. The theme's `base_radius = 4.0` is separate.

Use resolved kit radii directly. For custom shapes, `look.round(8.0)` gives 4.8 at 60%. For an inset, `concentric_round(outer_base, inset)` subtracts after scaling and clamps at zero. Where a decoration pack owns the perimeter, pass the fallback through `panel_corner_radius`. Share one contour for clipping, fill, border, focus and shadow. Keep padding and hit bounds fixed.

**Check square mode.** Rune reports 5 px on Columns badges and 2 px on scrollbar parts at 0%. Verify visibility; hidden parts can have zero extent. In Kylver keep circles that convey meaning (radio dot, status light, hue handle). Apply the user's setting to keycaps, labels, selections and scrollbars.

### Match distances by value

The two kits assign different names to equal gaps. With the default [Kylver mapping](../../crates/kylver-kit/src/look/palette.rs):

| Distance | Strata `space` | Kylver `space` | Use |
| ---: | --- | --- | --- |
| 2 | xxs | xxs | Adjacent line or navigation-row gap |
| 4 | xs | xs | Glyph-to-text gap, tight interior padding |
| 6 | sm | xs + xxs | Compact toolbar inset |
| 8 | md | sm | Related controls or label and value |
| 12 | lg | md | Rail padding, related rows within a group |
| 16 | xl | lg | Group interior, dialog action cluster |
| 24 | xxl | xl | Section separation, outer margin |

Kylver `xxl` is 36 px. Copying Strata's token name would add 12 px at each edge. Use the matching Kylver token. Count each separator once.

**Group by proximity.** In [Strata Settings](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-app/src/settings_dialog/controls.rs#L342-L410), 2 px joins a title to its explanation; 16 px separates that pair from its control, even when stacked. Try spacing before adding another border or card.

**Density controls.** Strata adjusts frame inset (0 → 4 px) and content padding (4 → 8 px) independently. The [18 px Airy probe](./examples/rune-tokyo-night-60-list-large.webp) changes both plus text size. [Separate probes](https://github.com/wmfeht/kylver-de/blob/e6a6e72afded730e911aa01d71b8d449c48ffd22/docs/proposals/ui/strata/density.md) isolate each effect.

## Information density

**Count the facts people can compare before scrolling.** To find the largest file, Compact List shows 22 sizes at once. Columns fits one more row but shows only the selected file's size.

### How much fits before scrolling

![Equal 308 px crops of Strata Columns. Compact fits eleven 28 px rows and Airy fits seven 44 px rows. The selected file alone shows its size.](./examples/example-rows.webp)

Each crop shows 308 px of rows from the same folder. Full-window counts below use 1200 × 760, 13 px JetBrains Mono and a Compact frame. Changing theme or corner style left the counts unchanged across [all eight combinations](https://github.com/wmfeht/kylver-de/blob/e6a6e72afded730e911aa01d71b8d449c48ffd22/docs/proposals/ui/strata/density.md).

| View | Compact | Airy | What the user can compare |
| --- | --- | --- | --- |
| [Columns](./examples/columns-compact-tokyo-night-60.webp) | 23 rows × 28 px | 14 rows × 44 px | Icons and names, with room for hierarchy or preview. |
| [List](./examples/list-compact-tokyo-night-60.webp) | 22 rows × 28 px | 14 rows × 44 px | Name, permissions, size, type and date. Headings cost 32 px of row space. |
| [Icons](./examples/icons-compact-tokyo-night-60.webp) | 8 × 4 tiles, 138 px high | 8 × 4 tiles, 148 px high | Artwork, names and sizes. |

**A complete row can still lose information.** List has 620 px between the first row and footer (y=108–728). Both densities leave 4 px unused. In Compact, 12 of the 22 type labels are shortened.

![Four representative List rows. All filenames fit; Markdown and plain-text type labels are shortened while CSV and JSON fit.](./examples/example-fields.webp)

### Where density changes abruptly

![The fifth Compact grid row at two heights. At 760 px the sizes are cut off. At 800 px all eight additional tiles fit.](./examples/example-grid.webp)

At 760 px high, Compact shows six extra filename boxes but none of their sizes. Another 40 px fits the entire fifth row: 32 → 40 tiles. Airy stays at 32. Test both sides of a grid breakpoint.

![Bottom of the Strata search palette. At 13 px both lines of the seventh result fit, but its row is clipped. At 18 px the sixth path crosses the footer boundary.](./examples/example-palette.webp)

At 13 px, search fits six full results and 42 px of a seventh. Both lines are readable, yet the target is incomplete. At 18 px, the sixth path's line box crosses the footer by 1 px. **Scroll the whole active row into view**, including focus and actions.

At 760 px high, General fits seven settings at widths of 1440, 1200 and 860 px. At [620 px](./examples/settings-13-620.webp), wrapping and a stacked stepper leave five. Keep the explanation and scroll the page.

### Applying this to Kylver

| Task | Keep visible for every choice | Show on selection or request |
| --- | --- | --- |
| Pick a network, output or device | Identity, active state and the fact that distinguishes similar entries, such as port or address suffix | Detailed properties, troubleshooting and infrequent actions |
| Launch an app or open a result | Name, icon and the path or source needed to distinguish duplicates | Long descriptions, secondary commands and uncommon shortcuts |
| Change a setting | Label, effective value and any prerequisite or consequence needed to decide | Extended examples and advanced options |
| Scan the bar | Current state and urgent conditions in stable slots | Descriptive text in the panel or tooltip; keep essential status available without hover |

**Progressive disclosure.** Keep the answer visible and reveal the alternatives on request. Strata shows the [selected decoding backend](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-app/src/settings_dialog/general_more.rs#L232-L263) before opening its menu. In Displays, keep brightness beside the display name; expand rotation and placement on demand.

**Check:** Count identifiable choices after wrapping. Eight outputs with two indistinguishable “USB Audio” entries give six clear choices. Showing ports can give seven clear choices even if wrapping costs a row.

## Horizontal and vertical alignment

**Align peers on both axes.** Define shared edges, centers and baselines in the parent. Keep them fixed across interaction states and corner styles.

![Measured General rows: all labels and descriptions start at x 305, all switches end at x 1145, and each switch shares its row’s vertical center with its text block.](./examples/alignment.webp)

*[General, Tokyo Night at 60%](./examples/general-tokyo-night-60.webp). Green marks column edges; dashed lines join text and switch centers. The guides held across four themes and both corner styles.*

### Horizontal placement: align columns

- **Labels:** Align titles, descriptions and errors. Reserve missing icon slots. Indent children; mirror leading and trailing edges in right-to-left layouts.
- **Values:** Align trailing digits and give units a column. Keep optional checks, shortcuts and arrows in fixed slots.
- **Grids:** Share heading, body and footer gutters. Center artwork in equal frames at its native aspect ratio. Align captions across each row. Reflow before labels and controls collide.

### Vertical placement: align what people see

| Peers | Alignment rule |
| --- | --- |
| Text on one line | Share the font baseline across sizes, weights, values and units. |
| Icon and label | Center the icon slot on the line box. In a centered button, center icon, gap and label as a group. |
| Icon or switch beside two lines | Center against the full text block, including the gap. Recalculate after wrapping. Use the title line alone only for a title-specific action. |
| Toolbar and dialog actions | Match heights and centers. Anchor badges without moving the underlying icon. |
| Vertical bar or icon rail | Use a common x center, equal slots and regular gaps. Exclude focus rings, indicators and dividers from content measurements. |

**Worked check.** Text at y=410, height 37, and a switch at y=416.5, height 24, both center at **428.5**. Rows repeat every 58 px. In [Delete](./examples/delete-tokyo-night-60.webp), unequal buttons share y=472.5. Derive the centers from available space.

### Different controls on one vertical edge

![Four controls of different widths align on the same right edge: a language picker, segmented choice, switch and stepper.](./examples/alignment-controls.webp)

In [wide General](./examples/wide-tokyo-night-60.webp), the picker, segments, switch and stepper span 160, 348, 46 and 104 px. Their frames **end at x=1278** across the section break. Labels start at x=412.

The last segment ends at x=1275, inset 3 px. Aligning that inner edge would push the frame too far right.

**Align the outer frame** at `guide − outer width`. In the [stacked layout](./examples/general-tokyo-night-60.webp), the full-width field inherits both guides.

### A shared centerline across the top bar

![The breadcrumb text, separators, toolbar glyphs and window controls share y 18. The seven buttons on the right have centers 24 pixels apart.](./examples/alignment-toolbar.webp)

In the [36 px Columns bar](./examples/rune-tokyo-night-60-columns.webp), targets (24 px at y=6), icons and breadcrumb line boxes (16 px at y=10) share **y=18**. Check shaped text baselines separately.

From the gear to the window controls, seven centers run from x=1038 to 1182 in 24 px steps. The illustration omits the empty middle.

**Kylver:** In a 30 px bar, start a 16 px icon at y=7 and a 20 px clock line at y=5. Both center at y=15. Let the title yield space first. Compact live values before hiding them: Strata's [media controls](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-components/src/media_player/transport.rs#L146-L189) combine elapsed and total time as `1:23/4:56`.

### Sidebar alignment across components

![Browser toggle and place icons share x 17. Settings search and navigation icons share x 57. The label columns and horizontal row centers are marked separately.](./examples/alignment-sidebars.webp)

Green shows icon centers, purple label starts and amber row centers. Coordinates refer to each original window.

- **[Browser](./examples/rune-tokyo-night-60-columns.webp):** The toolbar toggle (16 px at x=9) and four place icons (17 px at x=8.5) share **x=17**. Labels start at x=37. The Home icon starts at y=46.5 and its text at y=47; both center at y=55. Keep fractions until output scaling.
- **[Settings](./examples/general-tokyo-night-60.webp):** Search and navigation frames span x=37–261. Search (16 px at x=49) and navigation icons (18 px at x=48) share **x=57**. Search text starts at x=72, titles and subtitles at x=76. The General icon centers on both lines at y=144.

**Kylver:** Share an icon axis across header, search and navigation. When the rail collapses, recenter the column as a unit. Check the toggle and both ends of the rail together.

The guides above held across all four themes at both corner settings. The absolute coordinates belong to the captures; the relationships are what Kylver should preserve.

### Checking alignment

**Optical alignment.** In Strata's [16-unit placeholder artwork](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-kit/src/icons.rs#L310-L319), Pause centers at x=8. The Play triangle spans x=5–12.5, centering its bounds at 8.75. Inspect the visible weight of asymmetric shapes at actual size. Adjust shared artwork while keeping the slot and hit area centered.

**Check:** Compare edges, baselines and centers (`start + size / 2`) before rounding. Exclude shadows, halos and separators. Overlay guides at 1×, fractional scale and 2×. Allow **at most one physical pixel** of rasterization difference. Repeat for Inter and FiraCode Nerd Font in both corner styles, a wrapped label and a missing icon.

## Type and icons

**Hierarchy.** Read just the titles and values. If finding a setting requires every description, make the titles more specific. Strata's 13 px JetBrains Mono sample uses weight to separate name from value; its 8–48 px size setting scales the hierarchy.

| Example | Size / line, logical px | Weight | Kylver role |
| --- | --- | ---: | --- |
| General page title | 15 / 22 | 700 | One page heading |
| Rail label, setting name | 13 / 18 | 600 | Navigable destination or row title |
| Current value | 13 / 18 | 400 | Scannable value |
| Search field, dialog action | 13 / 20 | 400 | Editing or command |
| Row explanation | 12 / 17 | 400 | One consequence or prerequisite |
| Section label | 11 / 16 | 700 | Short uppercase group name |
| Rail subtitle | 11 / 16 | 400 | Disambiguation only |

**Kylver:** Scale from the configured base (default 12 px). Measure shaped text in Inter and FiraCode Nerd Font. Let instructions wrap and rows grow before clipping descenders. Preserve distinguishing suffixes and offer the full value for inspection or copying. Keep icons independent of font fallback.

**Pointer targets.** Start with 12 px status marks, 16 px actions and 20 px destination icons. At 13 px text, Strata's [slider](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-components/src/controls/slider/view.rs#L38-L60) gives a 6 px track and 16 px knob a 24 px hit height. All three scale with text. Aim for 24 × 24 logical px per action, 32 × 32 for close buttons and actions on transient surfaces. A single action can own the row. Test padded edges between neighboring targets for overlap.

## Color and contrast

### Source colors and Kylver equivalents

Raw values for `tokyo-night`, `catppuccin-latte`, `github-dark-high-contrast` and `gruvbox-light-hard` (displayed as Gruvbox Light). Resolve each role through Kylver's current theme.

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

Ratios show **background / raised surface** using `(lighter + 0.05) / (darker + 0.05)` on linearized sRGB luminance. Strata blends dim toward primary in 1/255 steps, targeting 4.5:1 then 3:1 respectively. Weak borders have a separate 3:1 correction.

| Theme | Resolved dim | Text | Dim | Accent | Danger |
| --- | --- | ---: | ---: | ---: | ---: |
| Tokyo Night | #767da6 | 11.14/9.63 | 4.50/3.89 | 7.14/6.18 | 4.60/3.97 |
| Catppuccin Latte | #696d83 | 7.06/6.57 | 4.51/4.20 | 4.34/4.04 | 4.80/4.46 |
| GitHub Dark High Contrast | #bdc4cc | 17.57/12.74 | 11.12/8.06 | 11.40/8.27 | 11.34/8.22 |
| Gruvbox Light | #665c54 | 8.01/6.43 | 5.92/4.75 | 6.00/4.81 | 7.83/6.28 |

**Kylver:** Require 4.5:1 for ordinary text (including hints, links and destructive labels), 3:1 for large text, essential icons, edges and focus indicators. Measure the final composite in each state. Tokyo Night's dim on raised fill (3.89:1) and Latte's accent on the background (4.34:1) need stronger ink for body text. Pair status colors with words or symbols.

### Where a stronger foreground is needed

Across [95 Strata palettes](https://github.com/wmfeht/kylver-de/blob/e6a6e72afded730e911aa01d71b8d449c48ffd22/docs/proposals/ui/strata/contrast.md), all resolved dim colors reach 4.5:1 on the background. On raised surfaces, 45 dim, 8 primary, 48 accent and 65 danger colors fall short. Check which pairs actually carry text.

**Kylver example: Arctic Dusk.** Opaque values from `data/themes/default.toml`:

| Text role | Base `#283641` | Raised `#303f4b` | Elevated `#394854` |
| --- | ---: | ---: | ---: |
| Strong `#d2dee4` | 9.04 | 7.90 | 6.87 |
| Base `#bbc9d2` | 7.32 | 6.40 | 5.56 |
| Muted `#90a3af` | 4.75 | 4.15 | 3.61 |
| Accent `#7ac0e2` | 6.18 | 5.40 | 4.70 |
| Danger `#e47f84` | 4.53 | 3.96 | 3.44 |

On this elevated fill, use `text.base` for device help (5.56:1). Muted blended toward strong gives `#a5b6c0` at 4.51:1 here. Recompute after theme changes. A danger icon can accompany a readable neutral “Remove device” label.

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

**Combined states.** When Strata's [selected tile](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-components/src/icons_grid/tile.rs#L65-L83) has keyboard focus, hover preserves its 2 px ring and [strengthens the default fill](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-kit/src/slots/icons.rs#L92-L121) from 22% to 30%. Use one resolved fill. Move the pointer off the tile: focus and selection must remain clear.

### Transparency and separation

Strata starts opaque. Transparency defaults are 15% base, 10% raised and 1.25× when unfocused (87.5% raised opacity). Overlays retain at least 72% opacity with frost (sigma 22), 82% without. Delete adds a roughly 55% scrim.

**Kylver:** Theme values are **opacity** (0.94 base, 0.96 raised); both overlay floors are zero. Test light and dark windows, busy wallpaper, inactive state and blur disabled. Apply blur once at the perimeter. Raise opacity until labels and focus pass; use opaque trusted prompts.

**Depth signals interaction.** Keep related rows flat. Float an [anchored menu](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-components/src/context_menu/view.rs#L452-L459) above its trigger. Give a [blocking dialog](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-components/src/dialog/shell.rs#L628-L645) a dimmed, inert backdrop.

## Settings

### Layout at four widths

| Viewport | Measured dialog | Rail | Behavior |
| --- | --- | ---: | --- |
| [1440 × 940](./examples/wide-tokyo-night-60.webp) | 1250 × 800 | 250 | Capped and centered; short controls fit beside their descriptions. |
| [1200 × 760](./examples/general-tokyo-night-60.webp) | 1152 × 711 | 250 | Labeled rail; language picker stacks under its label. |
| [860 × 640](./examples/compact-tokyo-night-60.webp) | 812 × 591 | 61 | Destinations reduce to icons; title remains in the page. |
| [620 × 560](./examples/narrow-tokyo-night-60.webp) | 572 × 511 | 61 | Narrow controls; fields spread across available width. |

**Strata breakpoints.** Clamp viewport width minus 48 px to 1–1250, then divide by text scale relative to 13 px. Below 1250, use compact content; below 900, collapse navigation; below 620, narrow controls. Full rail width is `round(75 + 175 × textScale)`. Insets (horizontal/top/bottom) change from 48/24/40 to 20/18/32, row padding from 18 to 10. Dependents indent 20.

**At 1200 px:** The 224 × 32 search field sits 16 px above 224 × 46 navigation entries on 48 px centers. The page scrolls below a 58 px header. Keep the 32 × 32 close control accessible. The 46 × 24 switch communicates state by thumb position in both shapes.

**Kylver:** Use available width and the user's font. Wrap labels, stack controls and collapse navigation as needed. Preserve focus, query, scroll position and drafts. Keep search and page title accessible. As in [Strata's rail](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-app/src/settings_dialog/mod.rs#L1116-L1137), show name tooltips on hover and focus when labels disappear. Preserve accessible names and selection at every width.

### Eight reference pages

| Strata view | Structure to carry over | Kylver application |
| --- | --- | --- |
| [General](./examples/general-catppuccin-latte-60.webp) | Sections of labeled rows, a short explanation, then a value, switch, stepper or segmented choice. | Use a switch for an immediate binary state, a short segment for visible exclusive choices and a searchable picker for a long list. Keep value and units together. |
| [Appearance](./examples/appearance-gruvbox-light-hard-0.webp) | Current theme, search, filter segments and a scrollable swatch catalog. Text, [shape](./examples/shape-tokyo-night-60.webp) and [effects](./examples/transparency-tokyo-night-60.webp) occupy separate groups. | State the effective value and inherited source once. Show a live sample with text, selection, focus and danger. Provide a route back to the inherited value. |
| [Actions](./examples/actions-tokyo-night-60.webp) | A short explanation, creation/import controls and an explicit empty list. The [editor](./examples/action-editor-tokyo-night-60.webp) opens as a dedicated form. | Choose one creation path per object type. Put secondary import beside it. Preserve drafts after invalid input; use a specific commit verb. |
| [Keyboard](./examples/keyboard-github-dark-high-contrast-0.webp) | Mode choice, find field, grouped commands and inline shortcut chips. [Capture](./examples/key-capture-github-dark-high-contrast-0.webp) takes over the edited row. | Name the command while listening. Keep Esc available to cancel, announce conflicts beside the binding and separate reset-one from reset-all. |
| [Integrations](./examples/integrations-catppuccin-latte-60.webp) | Refresh and open-folder actions above a grid of integrations with status and requirements. | Put the target and install state before actions. Explain a missing dependency where the blocked action appears. Collapse cards to one column before clipping actions. |
| [Updates](./examples/updates-gruvbox-light-hard-60.webp) | Version status and Check now precede automation, channel and release details. | Separate current state from policy. Keep a timestamp and a retry path on failure. Give long release notes their own scroll region. |
| [Diagnostics](./examples/diagnostics-tokyo-night-0.webp) | Explicit Run and Copy report actions with a sparse initial state. | Keep startup cheap. Show progress and scope. Disable copying until there is a report. Distinguish a partial result from a clean run. |
| [About](./examples/about-catppuccin-latte-0.webp) | Identity, version/build rows, one copy command and grouped links. | Use selectable values and a single concise copy action. Put links after the facts people need for bug reports. |

**Form check.** The [theme editor](./examples/theme-editor-tokyo-night-60.webp) buttons span y=718–750 while the dialog ends at 735: 15 px clipped in this capture. Pin actions outside the scrolling form. Focus the last field and verify its outline, inline remedy, Cancel and commit remain reachable.

## Collections and search

| Jump · 60% | Jump · 0% |
| --- | --- |
| ![Jump · 60%](./examples/jump-gruvbox-light-hard-60.webp) | ![Jump · 0%](./examples/jump-gruvbox-light-hard-0.webp) |

Strata keeps the toolbar and footer stable across views. Columns starts with a 300 px pane; List uses the remaining 998 px. Compare in logical pixels: the [2× probe](./examples/rune-tokyo-night-0-icons-2x.webp) renders 800 × 600 at 1600 × 1200. Keep the 32 px footer stable as shortcut hints and counts change.

**Kylver:** Use lists for metadata, grids for visual choice and adjacent panes for hierarchies. Preserve selected IDs through sorting, filtering and refresh. Distinguish active pane, keyboard cursor and selected set. Reflow grids around useful label widths and keep the active tile visible.

**Drag feedback.** Show an insertion line at the current valid drop position, including the [first slot in an empty group](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-components/src/sidebar/tests.rs#L785-L805). Clear it on drop or cancellation.

| Search intent | Strata evidence | Kylver contract |
| --- | --- | --- |
| Refine the current collection | [Ctrl+F](./examples/filter-tokyo-night-60.webp) edits inside the pane. [No matches](./examples/no-files-tokyo-night-60.webp) keeps the field. | Preserve scope and the original collection. Clear restores the previous selection if it is still present. |
| Go to a destination | [Ctrl+Shift+K](./examples/jump-tokyo-night-60.webp) presents a focused query above folder names and paths. | First result is actionable. Up/Down moves the highlight, Enter acts on it, Esc restores the caller. Keep the path or device identifier on the second line. |
| Search across scopes | [Ctrl+K](./examples/search-gruvbox-light-hard-0.webp) uses a centered palette and a status region. | State the searched scope. Keep the query when broadening scope; provide an explicit clear or change-scope action. |
| Find a setting | [Settings search](./examples/settings-search-catppuccin-latte-60.webp) narrows navigation. [Zero results](./examples/no-settings-catppuccin-latte-60.webp) preserves the query. | Put exact controls above page destinations. Reveal the matched row, focus it and show its page breadcrumb. Never send Enter to an invisible match. |
| Learn a command | [F1](./examples/shortcuts-tokyo-night-60.webp) lists shortcuts, and [typing](./examples/shortcut-filter-tokyo-night-60.webp) filters the reference. | Keep rare chords here. Limit inline hints to the actions valid for the current selection and input mode. |

**Jump palette:** 760 × 454, including a 58 px input band, 360 px results, 34 px footer and two 1 px rules. A 53 px row fits a 32 px thumbnail beside 30 px of text, plus 10 px above and below and a 1 px rule. On short screens remove secondary hints as whole commands. Keep query, active result and primary action visible.

## Menus and dialogs

| Permanent delete · 60% | Permanent delete · 0% |
| --- | --- |
| ![Permanent delete · 60%](./examples/delete-catppuccin-latte-60.webp) | ![Permanent delete · 0%](./examples/delete-catppuccin-latte-0.webp) |

**Visual weight.** Match sibling actions in height and type. Strata's [Settings buttons](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-app/src/settings_dialog/surfaces.rs#L111-L151) share 32 px height and 12 px side padding. At rest, only an enabled Confirm gets an accent border. In [Delete](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-components/src/dialog/footer_button.rs#L140-L155), danger ink identifies the consequence. Keep Cancel neutral and easy to find.

| Pattern | Measured example | Kylver behavior |
| --- | --- | --- |
| Toolbar popover | [Appearance](./examples/appearance-menu-tokyo-night-60.webp): about 291 × 525, 8 px from the right edge, 28 px choices, 2 px gaps | Align to the anchor, clamp to the usable output, flip when necessary and scroll the body. Reposition if scale or output changes. |
| Context menu | [File](./examples/entry-menu-gruvbox-light-hard-60.webp): 312 × 677, 26 px commands, 9 px from outer edge to row | Group by task, align icon, label and key columns. Separate irreversible actions. Use an ellipsis when another choice is required. |
| Inline change | [Rename](./examples/rename-tokyo-night-0.webp) shows the new name immediately and [reverts on denial](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-app/src/rename/tests/optimistic.rs#L84-L102) | Enter commits; Esc restores. On failure show the last confirmed name and keep the attempted edit available for correction. |
| Selection dialog | [Open With](./examples/open-with-catppuccin-latte-60.webp) puts the filter above the choices | Focus search immediately. Keep a persistent choice such as “Always use” separate from confirming one operation. |
| Editor | [New action](./examples/action-editor-gruvbox-light-hard-60.webp): 762 × 651 at 1200 × 760 | Place object identity and title first. Group related fields and put secondary settings behind a clear tab or disclosure. |
| Confirmation | [Permanent delete](./examples/delete-tokyo-night-60.webp): 560 × 244, 36 px close target, 32 px actions separated by 8 px | Identify the object and consequence, list affected subjects and offer one explicit destructive action. Choose safe initial focus for destructive or privileged work. |

**Interaction.** Focus the first relevant field or choice. Keep modal backgrounds inert. Moving keyboard focus should not reactivate hover under a stationary pointer. Esc cancels capture or editing, then the innermost menu or dialog. Restore focus to its trigger or nearest surviving row. Outside clicks may dismiss popovers; they must never confirm a destructive action or discard drafts. Expose roles and include the target in repeated action names. A [folder chooser](./examples/copy-to-catppuccin-latte-0.webp) keeps Cancel and Copy here at lower right; the [portal](./examples/portal-catppuccin-latte-0.webp) adds its own selection field.

## Feedback and motion

| Copy or move · 60% | Copy or move · 0% |
| --- | --- |
| ![Copy or move · 60%](./examples/drop-github-dark-high-contrast-60.webp) | ![Copy or move · 0%](./examples/drop-github-dark-high-contrast-0.webp) |

Strata keeps [code](./examples/code-tokyo-night-60.webp), [documents](./examples/document-tokyo-night-60.webp), [images](./examples/image-tokyo-night-60.webp), [routes](./examples/route-tokyo-night-60.webp) and [video](./examples/video-tokyo-night-60.webp) in the same preview pane. A [malformed route](./examples/broken-tokyo-night-60.webp) or [unavailable preview](./examples/locked-tokyo-night-60.webp) replaces only the viewer. Keep the list and recovery action in reach.

**Kylver state contract:**

| Condition | What the user should see and be able to do |
| --- | --- |
| First use | Name the missing object and provide one way to add it. Example: “No wallpaper folders” → Add folder. |
| Filtered to zero | Keep scope and query visible. Offer Clear filter or Search all. Preserve the source list. |
| Loading | Keep the header, selected object and final geometry stable. If the subject changes, stop showing the old subject's data. |
| Partial or stale | Identify the affected value and last successful refresh. Leave unrelated controls usable. |
| Unavailable service | State the missing dependency or permission. Offer Retry or Open settings. Avoid showing an empty success state. |
| Conflict | Show both identities and consequences. Prefer Cancel, Keep both and Replace to a generic Yes/No prompt. |
| Long operation | Show scope and measured progress. Strata [reserves width for transfer speed](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-components/src/progress_dock/dialog.rs#L27-L248); budget for changing digits and units so Cancel and Retry stay put. |
| Success | Reflect the new value immediately. Offer Undo for reversible work; avoid an extra modal acknowledgment. |

**Timing.** Strata waits [75 ms after focus changes](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-app/src/preview/session.rs#L229-L242) to update the preview. A [120 ms timer](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-app/src/preview/load.rs#L475-L491) shows the spinner only if the same preview is still pending and empty. The captures show resting geometry.

**Kylver:** Acknowledge input immediately. Delay the spinner so fast operations finish without flicker. Follow theme timing; with reduced motion, go straight to the final state. Verify focus, completion and permission decisions with animation off.

## Kylver surfaces

Use these examples to choose the checks that fit the surface you’re changing.

| Surface | Apply the standard | Example check |
| --- | --- | --- |
| Settings | Group by outcome. Show the effective value, the source of an inherited value and the one available override. Preserve navigation when jumping to a dependent row. | Reset a theme override and confirm the inherited value reappears. |
| Status bar | Default 30 px high; center 16 px glyphs in full-height targets at least 24 px wide. Reserve the widest clock and battery values. Use tabular figures. | Change `9:59 → 10:00` and `99% → 100%`. Adjacent buttons stay put. |
| Anchored panels | Stay on the trigger's output. Allow 8 px edge clearance where possible, 12–16 px padding, 32 px actions and a scrolling body. Keep shared header actions in [the same relative order](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-app/src/pane_header/actions.rs#L54-L104) across panels. | Open Audio, Network and Bluetooth near an output edge. Compare shared actions. |
| Launcher and pickers | Start with the palette's input/results/footer split. Keep an emphasized row in view, show why it matches and retain the query across scope changes. Let a grid use the same keyboard and empty-state rules. | Narrow the results to zero, then clear the filter and find the previous selection. |
| Notifications, HUD and OSD | [Pause expiry](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/docs/archives.md#L323-L327) on hover or focus; resume the remaining time on exit. Passive volume feedback leaves focus alone. Recording status persists until stopped. | Hover Dismiss while a second notification arrives. The first stays under the pointer. |
| Windows and overview | Keep decoration geometry and content clipping in sync. Separate drag, close and tab targets. Preserve the active marker over real thumbnails and at zero radius. Dismiss children before parents. | Drag a tab past Close and release. The window stays open. |
| Lock, authorization and sharing | Use a trusted opaque surface. Put requester identity and requested scope on separate lines. Keep password, Caps Lock and layout cues visible. Name the selected source; require an explicit choice before sharing. | Try a long requester ID with larger text. Keep the action and source visible. |

Implement shared behavior in [kylver-kit](../../crates/kylver-kit/src/look.rs) and [panel primitives](../../crates/kylver-kit/src/panel_ui.rs). Verify Settings destinations via [search](../../crates/kylver-settings/src/search_results.rs).

### Visual anti-patterns

**A long identifier takes over the heading.** In this Kylver sharing example, the app ID pushes “wants to share your screen” out of the heading. Give the action a stable heading and let the full requester wrap separately. Test a longer translation and large text together.

![Kylver review and proposal crops. The original truncates an app ID before the action; the proposal shows Share your screen above the full requester.](./examples/sharing-heading.webp)

**Quick checks:** Remove redundant headings and nested cards. If spacing already explains the groups, leave the dividers out. Reserve solid accent fills for the primary action in a group. If a value changes, the next button should stay under the pointer.

## Review checklist

1. **Freeze the fixture.** Record viewport, scale, font, density, theme, focus and selection. Include translated names, similar devices, a disabled row, empty results and a recoverable error.
2. **Isolate shape.** Hold typography and density fixed. Compare 0% and 60%, then the user's setting and 200%. Check for clipping and unexpected movement.
3. **Check contrast.** Try dark, light, high-contrast and custom palettes. Check the final composite, including selected + focused + hovered, disabled and inactive states.
4. **Stress layout.** Try the four Settings sizes, a short panel, fractional scale, 1× and 2×, both fonts and larger text. Reach the last row and every action.
5. **Use pointer and keyboard.** Test padded edges, tab order, arrows, filter, activate, Esc and focus return. Inspect accessible names, roles and states.
6. **Interrupt the task.** Remove a device, fail a permission, move outputs and disable blur and motion. A stale selection must never act on a different object.
7. **Verify [alignment](#horizontal-and-vertical-alignment).** Overlay column edges, baselines and row centers. Watch for drift as labels wrap, values change and focus moves.
8. **Measure [density](#information-density).** Record complete choices, visible distinguishing values and partial targets.
9. **Attach evidence.** Compare before and after with the same data. Record the build, expected bounds, observed changes and any exceptions. Label reference screenshots separately.
