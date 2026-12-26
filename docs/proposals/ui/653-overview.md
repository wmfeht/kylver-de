# Overview and stash: make obscured windows distinguishable

[Issue #653 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/653) · [All UI proposals](./README.md) · [Collections and search](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#collections-and-search)

The [repository screenshot](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/docs/screenshots/overview.webp) shows similar blurred previews with faint secondary labels. The isolated compositor verified filtering and stash restoration; its placeholder pixels cannot establish visual contrast.

## Design comparison

Opaque captions distinguish blurred terminals by directory. A lock replaces protected previews. The keyboard cursor, active workspace and stash count remain visible independently of the thumbnails.

### Workspace overview with focused, protected and stashed windows

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Workspace overview with focused, protected and stashed windows — rounded corners, Inter](./images/653-overview-rounded.webp)](./images/653-overview-rounded.webp) | [![Workspace overview with focused, protected and stashed windows — square corners, FiraCode Nerd Font](./images/653-overview-square.webp)](./images/653-overview-square.webp) |

## Walkthrough and verification

Filtering and stash restoration were exercised through the private compositor. The original capture comes from the repository’s desktop screenshots. Use readable, privacy-safe labels when a window preview is obscured. Verify activation and return with similar window titles.

Repository screenshot; geometry and interaction checks require separate verification.

<details>
<summary>Review captures (1)</summary>

**Overview and stash, cropped from the repository screenshot**

![Overview and stash, cropped from the repository screenshot](./images/review/653-overview.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-ssd/src/overview_card.rs) · [Kylver verification guide](../../architecture/computer-use.md)
