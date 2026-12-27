# Nine themes for Kylver

[Issue #726](https://github.com/wmfeht/kylver-de/issues/726) · [Compare all 36 wallpapers](all-36.webp) · [Photos and credits](CREDITS.md) · [Offline gallery](index.html)

**Design proposal.** Rename the default **Kylver** palette to **Everfjord**. Keep **Kylver Light** and **Kylver Dark** as independent stock themes, with their existing names and slugs. Add **Everforest** and **Osaka Jade**. Give each of the nine themes four wallpapers and its own window and shell treatment.

[![Nine desktop studies, one per theme, from Everfjord through Osaka Jade](overview.webp)](overview.webp)

These are rendered studies. Open `index.html` in a local checkout to switch between the desktop and the wallpaper alone. Use the arrow keys to compare photos, and Escape to return. On GitHub, follow the image links below. The planning files do not change an installed desktop.

## Compare the themes

Each row links to the four window states, a tiled desktop without title bars, four wallpaper previews and the proposed [#725 settings](https://github.com/wmfeht/kylver-de/blob/b15795cacd253e15a6cb693a9cf2adba1449200f/docs/proposals/ui/725-window-styles.md). The wallpaper named in the second column is the proposed starting image for a fresh install. Keep any explicit user selection.

| Theme and states | Starting image | Focus and movement | Review |
| --- | --- | --- | --- |
| [Everfjord](studies/everfjord.webp) | [Fjord in Fog](previews/everfjord-sheet.webp) | Shadow only, sharp corners. Amber marks a drag. | [Tiled](tiled/everfjord.webp) · [Recipe](recipes/everfjord.toml) · [Files](CREDITS.md#everfjord) |
| [Everforest](studies/everforest.webp) | [Ember Moss](previews/everforest-sheet.webp) | Sage edge with two soft shadows. Square windows. | [Tiled](tiled/everforest.webp) · [Recipe](recipes/everforest.toml) · [Files](CREDITS.md#everforest) |
| [Tokyo Night](studies/tokyo-night.webp) | [Electric Alley](previews/tokyo-night-sheet.webp) | Cyan edge and blue glow. Violet marks a drag. | [Tiled](tiled/tokyo-night.webp) · [Recipe](recipes/tokyo-night.toml) · [Files](CREDITS.md#tokyo-night) |
| [Kylver Dark](studies/kylver-dark.webp) | [Midnight Passage](previews/kylver-dark-sheet.webp) | Blue edge with a tight halo on ink black. | [Tiled](tiled/kylver-dark.webp) · [Recipe](recipes/kylver-dark.toml) · [Files](CREDITS.md#kylver-dark) |
| [Catppuccin Mocha](studies/catppuccin-mocha.webp) | [Mauve Twilight](previews/catppuccin-mocha-sheet.webp) | Mauve focus with a wider pink glow on drag. | [Tiled](tiled/catppuccin-mocha.webp) · [Recipe](recipes/catppuccin-mocha.toml) · [Files](CREDITS.md#catppuccin-mocha) |
| [Nord](studies/nord.webp) | [Polar Stillness](previews/nord-sheet.webp) | Frost edge. A deeper shadow lifts the dragged window. | [Tiled](tiled/nord.webp) · [Recipe](recipes/nord.toml) · [Files](CREDITS.md#nord) |
| [Gruvbox Dark](studies/gruvbox-dark.webp) | [Amber Canyon](previews/gruvbox-dark-sheet.webp) | Amber edge and short offset shadow. Square windows. | [Tiled](tiled/gruvbox-dark.webp) · [Recipe](recipes/gruvbox-dark.toml) · [Files](CREDITS.md#gruvbox-dark) |
| [Kylver Light](studies/kylver-light.webp) | [Soft Aperture](previews/kylver-light-sheet.webp) | Cobalt edge and gray shadow on white surfaces. | [Tiled](tiled/kylver-light.webp) · [Recipe](recipes/kylver-light.toml) · [Files](CREDITS.md#kylver-light) |
| [Osaka Jade](studies/osaka-jade.webp) | [Mossbound Steps](previews/osaka-jade-sheet.webp) | Mint hairline and layered green shadows. Glow only during movement. | [Tiled](tiled/osaka-jade.webp) · [Recipe](recipes/osaka-jade.toml) · [Files](CREDITS.md#osaka-jade) |

### Everfjord focus

Set roundness to **0%**. At rest, show a thin edge. On focus, remove the edge and glow. Use two `#101C26` shadows: 65% opacity, 5 px blur, 1 px spread, 2 px down; then 45%, 22 px blur, 2 px spread, 8 px down. Apply both to each focused shell surface. During a drag, show the amber edge on the grabbed window and a muted edge on displaced neighbors.

| Proposed: shadow only | Alternative: same shadows plus a 3 px top edge |
| --- | --- |
| [![Everfjord focused terminal and widgets with no border](studies/everfjord.webp)](studies/everfjord.webp) | [![Everfjord with a blue strip at the top of the focused terminal and widgets](studies/everfjord-top-bar.webp)](studies/everfjord-top-bar.webp) |
| [Tiled · shadow only](tiled/everfjord.webp) | [Tiled · top edge](tiled/everfjord-top-bar.webp) |

The top edge is a comparison option. Check shadow-only focus against dark water, pale ice and adjacent tiled windows before deciding whether the extra signal is needed.

### Keep both Kylver variants

| Kylver Light · cobalt on white | Kylver Dark · blue on ink |
| --- | --- |
| [![Kylver Light, with a white focused terminal](studies/kylver-light.webp)](studies/kylver-light.webp) | [![Kylver Dark, with a bright blue edge](studies/kylver-dark.webp)](studies/kylver-dark.webp) |

### Add two green palettes

| Everforest · sage on charcoal | Osaka Jade · mint on deep green |
| --- | --- |
| [![Everforest tiled over a mossy forest](tiled/everforest.webp)](tiled/everforest.webp) | [![Osaka Jade tiled beside a Japanese forest shrine](tiled/osaka-jade.webp)](tiled/osaka-jade.webp) |

- [Everforest](themes/everforest.toml) records the semantic colors from the installed study. Pair it with the [square-window recipe](recipes/everforest.toml). The stock version must work without a personal decoration pack or an absolute wallpaper path.
- [Osaka Jade](themes/osaka-jade.toml) combines the [upstream palette](https://github.com/omacom/omarchy-osaka-jade-theme/tree/bc18781cdd0102f86cbc3e82c6bd6d420c8025b9), all 16 ANSI slots, Kylver semantic tokens and the proposed style defaults. Preserve the [MIT notice](themes/Osaka-Jade-MIT.txt) when packaging. Its [four photos](previews/osaka-jade-sheet.webp) are from Japan, including an Osaka alley and Zenrin-ji in Kyoto. The two other photos have country-level locations.

## How the theme should behave

1. **Resolve by identity.** Change the default in [presets](../../../crates/kylver-tokens/src/presets.rs) and [default.toml](../../../data/themes/default.toml) together. Expose one stock Everfjord entry. Accept the legacy stock slug `kylver` on read, and write `everfjord` on the next explicit save. Preserve the underlying Arctic Dusk colors. Never redirect `kylver-light` or `kylver-dark`.
2. **Preserve user data.** Keep [loader precedence](../../../crates/kylver-tokens/src/loader/catalog.rs) for personal theme files. Resolve stock references in overrides and inheritance without renaming unrelated files. If a user already owns a destination slug, keep their data and expose a conflict before writing. Honor existing wallpaper paths and legacy `kylver/` directories. Avoid duplicate entries in the picker.
3. **Apply the four states.** Use [#725](https://github.com/wmfeht/kylver-de/issues/725) for At rest, Focused, Dragging and Moving. Resolve “use At rest” before applying the Focused border, glows and shadows to bar widgets and other shell surfaces. Keep decoration effects outside the client bounds. Preserve user overrides across theme changes. Editing a stock theme creates a persistent personal override; reset requires confirmation. Cloning copies the resolved settings and wallpapers under the new name.
4. **Install the wallpapers.** Use the [wallpaper folders](wallpapers/) under each theme slug. Package approved files through [xtask](../../../crates/xtask/src/lib.rs) for local and system installs. Use [wallpaper discovery](../../../crates/kylver-tokens/src/wallpaper.rs) and cover fit. Preserve a valid selected image. If it is missing, try the theme’s starting image, then another readable entry, then the base surface color. The desktop must work offline.
5. **Keep previews in sync.** Appearance should show the same name, palette, wallpaper count and selected background as the compositor. Apply the active palette to external apps through App Sync. The terminal illustrates [#729’s Fastfetch mountain mark](https://github.com/wmfeht/kylver-de/issues/729); that plugin is tracked separately.

## Acceptance checks

- [ ] A fresh install lists nine stock themes. A legacy `kylver` configuration opens Everfjord. Existing Light and Dark selections, custom overrides, wallpapers and clones survive upgrade and restart.
- [ ] Preview, cancel, apply, clone and reset preserve the correct stock or personal state. Test conflicting names and unavailable files without overwriting user data.
- [ ] Four wallpaper choices per theme are discoverable offline in both install layouts. Check the credit and checksum for every packaged image against [the manifest](sources.json).
- [ ] Compare each recipe at 1× and 2× with the [UI review checklist](../../ui-style-guide/README.md#review-checklist). Check legibility on the brightest and darkest photos, with blur disabled and with user roundness overrides. Shell widgets match the resolved Focused style.
- [ ] In the 1440 × 900 tiled fixture, the editor takes 55% of usable width, with 10 px inner gaps and 12 px outer gaps. Focus changes preserve client bounds. The alternative Everfjord edge changes only the top 3 px of the focused tile.
- [ ] Exercise the catalog, migration, wallpaper fallback and selection persistence in headless tests. Compare compositor captures to these studies before updating snapshots.

## Files and rights

The [recipes](recipes/) are proposed TOML fragments for the window style model in [PR #727](https://github.com/wmfeht/kylver-de/pull/727). Preview corner radii describe the intended result at the indicated scale. The [theme studies](themes/) are reference inputs for implementation. Do not install the planning directory wholesale.

The photographs retain the [Unsplash License](https://unsplash.com/license). Keep their [credits and source links](CREDITS.md) with the assets. The project MIT license covers Kylver’s own work. Review third-party rights in visible signs, artwork or people before release. See [Unsplash’s terms](https://unsplash.com/terms).
