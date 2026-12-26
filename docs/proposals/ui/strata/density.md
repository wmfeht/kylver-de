# Measuring information density in Strata

[Design guidance](./README.md#information-density) · [Original capture index](./captures.md)

These **64 additional captures** test spacing and legibility with populated collections. They are separate from the 714 reference captures. All use Strata `f1e0c737` at 1× output. Measurements use logical pixels. The four annotated comparisons in the guide are crops of these captures.

## Browser comparison

At 1200 × 760, keep text at 13 px and frame spacing Compact. Change `browser_density` from Compact to Airy. For each mode, the same 64 numbered files appear in the same order. Each link opens a full-resolution render. The percentages are corner roundness.

| View | Tokyo Night | Catppuccin Latte | GitHub Dark High Contrast | Gruvbox Light Hard |
| --- | --- | --- | --- | --- |
| List · Compact | [60%](./density/list-compact-tokyo-night-60.webp) · [0%](./density/list-compact-tokyo-night-0.webp) | [60%](./density/list-compact-catppuccin-latte-60.webp) · [0%](./density/list-compact-catppuccin-latte-0.webp) | [60%](./density/list-compact-github-dark-high-contrast-60.webp) · [0%](./density/list-compact-github-dark-high-contrast-0.webp) | [60%](./density/list-compact-gruvbox-light-hard-60.webp) · [0%](./density/list-compact-gruvbox-light-hard-0.webp) |
| List · Airy | [60%](./density/list-airy-tokyo-night-60.webp) · [0%](./density/list-airy-tokyo-night-0.webp) | [60%](./density/list-airy-catppuccin-latte-60.webp) · [0%](./density/list-airy-catppuccin-latte-0.webp) | [60%](./density/list-airy-github-dark-high-contrast-60.webp) · [0%](./density/list-airy-github-dark-high-contrast-0.webp) | [60%](./density/list-airy-gruvbox-light-hard-60.webp) · [0%](./density/list-airy-gruvbox-light-hard-0.webp) |
| Columns · Compact | [60%](./density/columns-compact-tokyo-night-60.webp) · [0%](./density/columns-compact-tokyo-night-0.webp) | [60%](./density/columns-compact-catppuccin-latte-60.webp) · [0%](./density/columns-compact-catppuccin-latte-0.webp) | [60%](./density/columns-compact-github-dark-high-contrast-60.webp) · [0%](./density/columns-compact-github-dark-high-contrast-0.webp) | [60%](./density/columns-compact-gruvbox-light-hard-60.webp) · [0%](./density/columns-compact-gruvbox-light-hard-0.webp) |
| Columns · Airy | [60%](./density/columns-airy-tokyo-night-60.webp) · [0%](./density/columns-airy-tokyo-night-0.webp) | [60%](./density/columns-airy-catppuccin-latte-60.webp) · [0%](./density/columns-airy-catppuccin-latte-0.webp) | [60%](./density/columns-airy-github-dark-high-contrast-60.webp) · [0%](./density/columns-airy-github-dark-high-contrast-0.webp) | [60%](./density/columns-airy-gruvbox-light-hard-60.webp) · [0%](./density/columns-airy-gruvbox-light-hard-0.webp) |
| Icons · Compact | [60%](./density/icons-compact-tokyo-night-60.webp) · [0%](./density/icons-compact-tokyo-night-0.webp) | [60%](./density/icons-compact-catppuccin-latte-60.webp) · [0%](./density/icons-compact-catppuccin-latte-0.webp) | [60%](./density/icons-compact-github-dark-high-contrast-60.webp) · [0%](./density/icons-compact-github-dark-high-contrast-0.webp) | [60%](./density/icons-compact-gruvbox-light-hard-60.webp) · [0%](./density/icons-compact-gruvbox-light-hard-0.webp) |
| Icons · Airy | [60%](./density/icons-airy-tokyo-night-60.webp) · [0%](./density/icons-airy-tokyo-night-0.webp) | [60%](./density/icons-airy-catppuccin-latte-60.webp) · [0%](./density/icons-airy-catppuccin-latte-0.webp) | [60%](./density/icons-airy-github-dark-high-contrast-60.webp) · [0%](./density/icons-airy-github-dark-high-contrast-0.webp) | [60%](./density/icons-airy-gruvbox-light-hard-60.webp) · [0%](./density/icons-airy-gruvbox-light-hard-0.webp) |

### Count what is actually visible

Read the intersection of the scroll viewport and the space above the footer. A complete row starts and ends inside that area. Count only visible fields; some records are present in the Rune tree below the viewport or at zero opacity. A complete row can still contain abbreviated text. Check the rendered text separately against the fixture.

| View | First row y | Available height | Row or tile height | Complete items | Name boxes fully in view | Sizes visible |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Columns · Compact | 76 | 652 | 28 | 23 | 23 | 1 |
| Columns · Airy | 76 | 652 | 44 | 14 | 15 | 1 |
| List · Compact | 108 | 620 | 28 | 22 | 22 | 22 |
| List · Airy | 108 | 620 | 44 | 14 | 14 | 14 |
| Icons · Compact | 72 | 656 | 138 | 32 | 38 | 32 |
| Icons · Airy | 72 | 656 | 148 | 32 | 32 | 32 |

In the resting Columns view, the first entry is selected. Its size badge is painted; the other badges have zero opacity. In Airy Columns, 36 px of the next 44 px row are visible, enough for its name. In Compact Icons, the fifth row starts at y=624 and the footer begins at y=728. Six short labels end at y=727, while two wrap below the boundary. Count all eight as partial tiles.

For uniform rows, use `floor((bottom − firstRowTop) / rowStride)` when the stride includes separators. For a grid, multiply by the number of complete columns. If the question is “can I compare file sizes?”, use the final column of the table. To compare file types, verify that the visible portions distinguish the relevant formats. In the Compact List sample, six Markdown and six plain-text descriptions are shortened in the 120 px Type column.

## One change at a time

The following probes use Tokyo Night at 60% roundness. Each comparison starts from 13 px text with both densities Compact. The first two probes use List at 1200 × 760.

| Change | Observation |
| --- | --- |
| [Only frame density → Airy](./density/list-frame.webp) | Header 36 → 44 px; sidebar target 24 → 32 px. First file y=108 → 124. Rows stay at 28 px; 22 → 21 fit. |
| [Only text → 18 px](./density/list-text.webp) | Header 36 → 41 px. First file y=118. Row height grows to 35 px; 17 fit. |
| [Compact Icons at 1200 × 800](./density/icons-compact-800.webp) | 696 px available. Five 138 px rows fit, leaving 6 px. Eight columns give 40 full tiles. |
| [Airy Icons at 1200 × 800](./density/icons-airy-800.webp) | Same height. Four 148 px rows fit, leaving 104 px. Eight columns give 32 full tiles. |

These results separate the effects combined in the original [18 px Airy probe](./images/rune-tokyo-night-60-list-large.webp). In `crates/strata-kit/src/density.rs`, content padding changes both row sizing and grid margins; frame inset changes the surrounding bars and sidebar. The browser's Airy setting does not uniformly enlarge every control.

## Search and Settings

QA drive searched a private home containing 16 files named `quarterly-01.txt` through `quarterly-16.txt` in `Reports`. The query was `quarterly`. The results area stays 360 px high. The three captures use the same 1200 × 760 window.

| Probe | Row height | Full targets | Additional visible content |
| --- | ---: | ---: | --- |
| [Compact, 13 px](./density/palette-compact.webp) | 53 | 6 | 42 px of the seventh row, including both text lines |
| [Airy content, 13 px](./density/palette-airy.webp) | 53 | 6 | Same as Compact; the palette has its own spacing |
| [Compact, 18 px](./density/palette-text.webp) | 62 | 5 | 50 px of the sixth row; the path line box extends 1 px past the body; the glyphs remain readable |

At a constant 760 px height the General page's scroll viewport is 653 px tall. Count a setting once when its whole row fits, including label, explanation and control. Exclude section headings and rail destinations. Each count below links to its capture.

| Window width | 13 px: complete settings | 18 px: complete settings | Rail width at 13 / 18 px |
| ---: | ---: | ---: | ---: |
| 1440 | [7](./density/settings-13-1440.webp) | [5](./density/settings-18-1440.webp) | 250 / 317 |
| 1200 | [7](./density/settings-13-1200.webp) | [5](./density/settings-18-1200.webp) | 250 / 61 |
| 860 | [7](./density/settings-13-860.webp) | [5](./density/settings-18-860.webp) | 61 / 61 |
| 620 | [5](./density/settings-13-620.webp) | [4](./density/settings-18-620.webp) | 61 / 61 |

At 1200 × 760, changing [only browser content to Airy](./density/settings-airy.webp) leaves the seven complete General settings unchanged. At 13 px, narrowing from 1440 to 1200 stacks the language picker and unit selector. Their row heights grow from 73 px each to 105 and 109 px, while ordinary switch rows shrink from 73 to 57 px. The count stays at seven even though the composition changes.

## Repeat the measurement

Use the [isolated QA workflow](./captures.md#repeat-a-baseline) and run the wrappers serially. For the browser sample, the folder is `target/rune-tool/kylver-density/Records`. Files are numbered `01` through `64` followed by a space, the corresponding name below and a repeating `.md`, `.txt`, `.csv`, `.json` extension. File number *n* contains *n* repetitions of `Line of fixture data.` followed by a newline per repetition (22 bytes per line). Set the modification time to Unix timestamp `1700000000`.

```text
Agenda Atlas Budget Cards Changelog Charts Codes Contacts
Dates Drafts Events FAQ Figures Fonts Forms Goals
Guide Ideas Index Invoice Items Labels Launch Layout
Links List Log Maps Media Memo Metrics Minutes
Names Notes Outline Pages Photos Plan Prices Profile
Projects Quotes Rates Readme Receipt Report Review Roadmap
Roles Rules Schedule Screens Slides Specs Status Styles
Survey Tasks Team Themes Timeline Tools Travel Updates
```

```sh
./scripts/rune-tool.sh --dir target/rune-tool/kylver-density/Records \
  --pref theme=tokyo-night --pref corner_roundness=60 --pref browser_mode=list \
  --pref text_size=13 --pref frame_density=compact --pref browser_density=compact \
  -- --size 1200x760 --scale 1 --settle \
  --snap target/rune-tool/density-list.png --tree target/rune-tool/density-list.json
```

Repeat with distinct outputs for each mode and density. In the Rune tree inspect `row-*`, `footer`, `label`, `cell-size`, `details` and `badge`. For search, open Ctrl+K and wait for the fixtures to be listed. Inspect `palette-body` and `result-*`. For Settings, use `Ctrl+,` → General, resize to each width and inspect `settings-page` and `settings-search-row-*`. Keep scroll position at the top. These are reference observations for the specified data and locale, not minimum counts for every language or every Kylver panel.
