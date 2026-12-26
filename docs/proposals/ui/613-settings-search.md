# Settings search: rank direct controls above page links and make Enter predictable

[Issue #613 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/613) · [All UI proposals](./README.md)

From Appearance, search `drag`. Four page links precede Tap-and-Drag. Enter opens Appearance. Searching `hdr` also routes to Appearance. Page controls and result badges make it hard to tell which result will open. Keep the prerequisite behavior from [#402](https://github.com/wmfeht/kylver-de/issues/402).

## Design comparison

### Settings search A with the direct control first

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Settings search A with the direct control first — rounded corners, Inter](./images/613-search-sidebar-rounded.webp)](./images/613-search-sidebar-rounded.webp) | [![Settings search A with the direct control first — square corners, FiraCode Nerd Font](./images/613-search-sidebar-square.webp)](./images/613-search-sidebar-square.webp) |

### Compact search B with a Back action

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Compact search B with a Back action — rounded corners, Inter](./images/613-search-compact-rounded.webp)](./images/613-search-compact-rounded.webp) | [![Compact search B with a Back action — square corners, FiraCode Nerd Font](./images/613-search-compact-square.webp)](./images/613-search-compact-square.webp) |

## Walkthrough and verification

Use **A** as the starting point: one-line sidebar destinations, a single highlighted action, state on that row and related pages below. In compact mode compare **B** with a Back path. Both follow the user’s theme. Have `first_result_target` and the list consume one ordering. In `view.rs`, avoid appending filtered page content or duplicate links after results. Try `drag` and `hdr` from Appearance, Enter, Back, then a query with no hits.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (3)</summary>

**Current search results**

![Current search results](./images/review/613-drag-results.webp)

**HDR search from Appearance**

![HDR search from Appearance](./images/review/613-hdr-results.webp)

**Destination after Enter**

![Destination after Enter](./images/review/613-hdr-destination.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/search_results.rs) · [Kylver verification guide](../../architecture/computer-use.md)
