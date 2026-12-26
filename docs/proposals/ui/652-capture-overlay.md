# Capture overlay: make full-screen fallback an explicit decision

[Issue #652 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/652) · [All UI proposals](./README.md)

Source review: untouched Region mode currently accepts Enter for full screen, with a hint and the regression test `initial_region_mode_preserves_full_screen_shortcut`. Window mode may also resolve to full screen if no target exists. This is an intentional shortcut with a scope trade-off.

## Design comparison

### Region capture before a selection is made

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Region capture before a selection is made — rounded corners, Inter](./images/652-capture-overlay-rounded.webp)](./images/652-capture-overlay-rounded.webp) | [![Region capture before a selection is made — square corners, FiraCode Nerd Font](./images/652-capture-overlay-square.webp)](./images/652-capture-overlay-square.webp) |

### Recording details and Stop action at 320 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Recording details and Stop action at 320 px — rounded corners, Inter](./images/637-capture-panel-rounded.webp)](./images/637-capture-panel-rounded.webp) | [![Recording details and Stop action at 320 px — square corners, FiraCode Nerd Font](./images/637-capture-panel-square.webp)](./images/637-capture-panel-square.webp) |

## Walkthrough and verification

The preferred proposal disables Record region until the user selects a valid target, with `3` followed by Enter for Screen. If the existing shortcut is retained, show “Record full screen” or “Capture full screen” before accepting it. Test the resolver, toolbar and keyboard together against `initial_region_mode_preserves_full_screen_shortcut`. The second comparison shows the separate recording panel ([#637](./637-capture-panel.md)).

Proposed UI only. Check behavior with synthetic targets.

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-shell-ui/src/capture_overlay.rs) · [Kylver verification guide](../../architecture/computer-use.md)
