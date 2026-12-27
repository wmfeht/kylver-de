# Window styles and personal themes

[Issue #725](https://github.com/wmfeht/kylver-de/issues/725) · [UI style guide](../../ui-style-guide/README.md) · [Offline gallery](./725-window-styles.html)

**Design proposal.** In Windows & Workspaces, choose a window state to edit its border, glow and shadow. In Appearance, see where the active theme is saved, restore a stock theme or make a named copy.

| Before · Settings capture | After · Select a preview to edit it |
| :---: | :---: |
| [![Current Windows & Workspaces with layout, spacing and workspaces](./images/review/725-before.webp)](./images/review/725-before.webp) | [![Proposed Window styles shortcuts below Workspaces](./images/725-after.webp)](./images/725-after.webp) |

The two Settings captures in this proposal come from the offline driver. All other images are Doop studies. Select any image to see it at full size. The [gallery](./725-window-styles.html) opens locally from a checkout and includes all 25 images. Follow its links to step through the state editor, color picker and theme dialogs without Doop.

## Window styles

| Rounded · Inter | Square · FiraCode Nerd Font |
| :---: | :---: |
| [![Rounded windows in Inter before and after](./images/725-comparison.webp)](./images/725-comparison.webp) | [![Square windows in FiraCode Nerd Font before and after](./images/725-comparison-square.webp)](./images/725-comparison-square.webp) |

The comparison illustrates the [default decoration pack](../../../decorations/default/decoration.luau) on a tiled terminal. It preserves the blue focus and amber drag treatments. The neighbor moving aside gets a thinner edge and a shorter shadow. Keep its content bounds fixed.

| State | When it applies | Outside border | Glow | Black shadow |
| --- | --- | --- | --- | --- |
| [At rest](./images/725-at-rest.webp) | Stationary and unfocused | 2 px, `border.subtle` | Off | 38%, blur 20 px, Y 8 px |
| [Focused](./images/725-focused.webp) | Receives keyboard input | 2 px, `border.accent` | Outer `surface.accent` at 26%, blur 18 px, spread 1 px; inner `border.accent` at 14%, blur 4 px | Same defaults as At rest |
| [Dragging](./images/725-dragging.webp) | The user holds the window for a move | 3 px, `text.warning` | Outer `text.warning` at 32%, blur 22 px, spread 2 px | 55%, blur 32 px, Y 16 px, spread 2 px |
| [Moving](./images/725-moving.webp) | A neighbor shifts to make room during a drag, until it settles | 1 px, `text.muted` | Off | 24%, blur 10 px, Y 4 px |

These are proposed Arctic Dusk defaults. Unspecified offsets and spreads are zero. Keep the theme's radius and roundness. **Dragging takes priority over Moving, then Focused, then At rest.** A resize, workspace switch or unrelated animation never triggers Moving. Draw valid drop targets separately so a displaced neighbor cannot imply a valid drop.

[![Dragging with a three-pixel amber border, outer glow and deeper shadow](./images/725-dragging.webp)](./images/725-dragging.webp)

### Inheritance and color

- At rest is the base state. [Focused](./images/725-focused-linked.webp), [Dragging](./images/725-dragging-linked.webp) and [Moving](./images/725-moving-linked.webp) each have their own **Use At rest style** switch. While linked, show the effective values read-only and offer **Edit At rest**. Retain the state's edits and restore them when unlinked.
- Otherwise, resolve each field from the theme's default for that state and apply only explicit edits. Show which fields changed. Reset one field or the selected state without deleting the theme copy.
- **Bar widgets, panels, menus, the launcher, dialogs, notifications and HUDs follow the resolved Focused style.** If Focused follows At rest, they do too. Honor shell and bar effect switches. Apply enabled effects once around the surface. Dragging another window never changes them.
- Offer the same color menu for each layer. Group tokens by Border, Surface and Text. Show a swatch, name, current hex value and selection mark. Keep a token reference live; keep a custom RGB value fixed. Store opacity separately. If a token disappears, retain the reference, warn and use the layer's default.

| Choose a theme color | Choose a fixed color |
| :---: | :---: |
| [![Theme color menu with swatches and hex values](./images/725-theme-colors.webp)](./images/725-theme-colors.webp) | [![Custom color picker with old and new colors](./images/725-custom-color.webp)](./images/725-custom-color.webp) |

| Border · Accent | Custom · #C5A3FF |
| :---: | :---: |
| [![Theme accent border with the theme glow unchanged](./images/725-theme-override.webp)](./images/725-theme-override.webp) | [![Custom lavender border with the theme glow unchanged](./images/725-custom-override.webp)](./images/725-custom-override.webp) |

### Rendering and migration

The [Settings preview](../../../crates/kylver-settings/src/pages/windows.rs), shell and compositor should share a single resolver. Pass the resolved layers to the [decoration engine](../../../crates/kylver-compositor/src/backend/scene/decorations.rs) and [renderer](../../../crates/kylver-compositor/src/backend/scene/render_windows.rs). Keep pack geometry, clipping, multiple layers, overview indicators and fullscreen suppression. A change in border width must leave client size and input targets alone.

For older packs, map base, focused and grabbed rules to At rest, Focused and Dragging. Default Moving to At rest for themes without a Moving definition. Migrate explicit window overrides only where the new key is absent. Preserve existing bar and panel switches.

Start transitions from the current frame, including when a drag reverses. Use the theme spring for sizes, offsets and opacity. Blend premultiplied colors in linear light. Fade unmatched layers and crossfade placement changes. Apply the final style immediately with motion disabled. [Rendering notes](./images/725-behavior.webp)

Proposed excerpt from a complete user theme. The keys illustrate the design and are not part of the current loader.

```toml
window_styles.moving.use_at_rest = true
window_styles.dragging.border.color = { token = "border.accent" }
window_styles.focused.glow.outer.color = "#C5A3FF"
```

## Appearance and theme ownership

| Before · Appearance capture | After · Stock theme |
| :---: | :---: |
| [![Current Appearance theme and library](./images/review/725-appearance-before.webp)](./images/review/725-appearance-before.webp) | [![Stock theme with Clone theme available](./images/725-stock.webp)](./images/725-stock.webp) |

### First edit

On the first saved change to a stock theme, save a **complete user copy** under the same theme ID in `$XDG_CONFIG_HOME/kylver/themes/` (normally `~/.config/kylver/themes/`). Include every default, the edit and the bundled assets. Record the stock origin. This alias takes precedence over the installed theme on subsequent edits, selection, restart and upgrade. Show one entry marked **Modified**. Previewing, cancelling or submitting an unchanged value creates nothing.

This applies to edits from any page, including Window styles. Preserve the snapshot's original defaults alongside the edits so a field reset can remove an override without changing the rest of the copy. Switching to another theme loads that theme's own settings. Existing user customizations must survive migration.

| Modified · One library entry | Reset to stock · Cancel has initial focus |
| :---: | :---: |
| [![Modified theme with Reset to stock and Clone theme](./images/725-modified.webp)](./images/725-modified.webp) | [![Confirmation naming the configuration to be permanently deleted](./images/725-reset.webp)](./images/725-reset.webp) |

### Reset to stock

Show **Reset to stock…** only for an alias. Before confirmation, verify that the original stock theme is available. Name the theme in the modal and state that the action **permanently deletes its user configuration**, including saved window styles, wallpaper settings and private copies of bundled images. Focus Cancel. Escape, Cancel and closing the dialog leave the configuration intact.

Only **Delete changes and reset** removes the confirmed alias and restores the installed stock version. Preserve original images, shared assets, other themes, independent clones and all unrelated settings. If the target changes or the stock version disappears, cancel the operation and explain why. Keep reset separate from [removing an independent theme](../../../crates/kylver-services/src/theme/removal.rs).

### Clone theme

Offer **Clone theme…** on stock, modified and custom themes. Require a unique, valid name. Check the normalized ID for collisions and show errors beside the field. The proposed **Clone and use** action activates the copy only after saving succeeds. Keep the original unchanged.

| Clone a stock theme | New entry · Kylver Studio |
| :---: | :---: |
| [![Name a clone of the stock theme](./images/725-clone.webp)](./images/725-clone.webp) | [![Independent clone and its stock source in the library](./images/725-custom.webp)](./images/725-custom.webp) |

| Clone a modified theme | The copy retains the edits |
| :---: | :---: |
| [![Clone the modified theme with its edits](./images/725-clone-modified.webp)](./images/725-clone-modified.webp) | [![Custom copy with the modified source still available](./images/725-custom-from-modified.webp)](./images/725-custom-from-modified.webp) |

Copy **all bundled wallpaper files**, including unused stock wallpapers, into a directory owned by the new theme. Rewrite image references and duplicate mode, fit, span and per-monitor selections under the new ID. Do not move or delete external originals. A clone must still work after the source is reset, updated or removed.

Stage and validate the complete theme, images and wallpaper state before publishing a change. Roll back partial writes on failure. Keep the previous selection active, preserve the proposed name and offer Retry. [Theme storage notes](./images/725-theme-guidance.webp)

### What a complete copy includes

Use the [theme schema](../../../crates/kylver-tokens/src/loader/schema.rs) and [wallpaper state](../../../crates/kylver-tokens/src/wallpaper.rs) as the inventory. Preserve the distinction between optional values and explicit overrides.

| Group | Contents |
| --- | --- |
| Identity and shape | Name, preset, light/dark mode, base radius, roundness, decoration pack selection |
| Palette | Surface, border and text roles, status colors, optional 16-color ANSI palette and external application mappings |
| Typography and spacing | Sans and monospace fonts, base size, spacing scale, bar height, inner and outer window gaps |
| Motion and transparency | Animation switch, spring stiffness and damping, workspace slide gap, opacity, frost, blur and unfocused multiplier |
| Effects | Shadow and glow parameters, bar and panel borders, bar effects and shell inheritance switches |
| Wallpapers | Default path and fit, bundled files and the theme's entries in `wallpapers.toml` |
| Proposed additions | Four window styles, inheritance flags, saved edits, source identity and ownership of copied assets |

## Review and verification

- Compare the two 1440 × 900 offline captures with the proposed layouts. Keep Master Stack, 10/12 px gaps and five workspaces fixed. The terminal studies use 184 × 96 px content bounds at 8 px and zero radius. Repeat the [UI checklist](../../ui-style-guide/README.md#review-checklist) at narrow widths, larger text, fractional scale and with motion off.
- Drag a focused window past another, reverse direction and cancel. Verify the four states, drop target, unchanged client geometry and stable shell surfaces. Toggle each inheritance switch independently and check that saved edits return.
- Change only the Dragging border, once by token and once by hex. Check the glow and shadow remain unchanged. Change the palette, remove a referenced token and restore it.
- Preview and cancel, then save one edit. Switch away, restart and return. Verify the complete alias wins. Clone with multiple wallpapers, reset the source and verify every file and display assignment still works. Try a duplicate name, a missing asset and a failed write.
- Test reset with Cancel, Escape, a missing stock theme and explicit confirmation. Verify focus returns and only the intended copy is removed.

**Sources.** The offline Settings fixtures used `kylver-dev-driver --stdio --view settings` with `--settings-target windows` and `--settings-target appearance`. The Windows capture was taken at `ac8fdf84`; the Appearance capture followed the documentation update at `ec1d73ee`. The proposed interactions are illustrative. The local Doop links require the original workspace: [canvas](http://localhost:4300/c/ciZGExQpKv?page=vXnL2f2XUp), [window styles](http://localhost:4300/c/ciZGExQpKv/proto?page=vXnL2f2XUp), [Appearance](http://localhost:4300/c/ciZGExQpKv/proto?frame=llPJyQy6zK).
