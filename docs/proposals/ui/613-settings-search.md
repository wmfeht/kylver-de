# Settings search: rank direct controls above page links and make Enter predictable

[Issue #613 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/613) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

From Appearance, search `drag`. Four page links precede Tap-and-Drag. Enter opens Appearance. Searching `hdr` also routes to Appearance. Page controls and result badges make it hard to tell which result will open. Keep the prerequisite behavior from [#402](https://github.com/wmfeht/kylver-de/issues/402).

## Design comparison

Tap-and-Drag appears first for “drag”. The selected row names its prerequisite, Tap-to-Click. Enter takes you there without changing it. Back returns to the query.

### A · Search with the direct match and its prerequisite first

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![A · Search with the direct match and its prerequisite first — rounded corners, Inter](./images/613-search-sidebar-rounded.webp)](./images/613-search-sidebar-rounded.webp) | [![A · Search with the direct match and its prerequisite first — square corners, FiraCode Nerd Font](./images/613-search-sidebar-square.webp)](./images/613-search-sidebar-square.webp) |

### B · Compact search with a Back action

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![B · Compact search with a Back action — rounded corners, Inter](./images/613-search-compact-rounded.webp)](./images/613-search-compact-rounded.webp) | [![B · Compact search with a Back action — square corners, FiraCode Nerd Font](./images/613-search-compact-square.webp)](./images/613-search-compact-square.webp) |

## Walkthrough and verification

Try `drag` and `hdr` from Appearance at both sides of the 880 px breakpoint. Use the same ordering for the visible rows, selection and `first_result_target`. Open a result, go back, and try a query with no matches. Check that the page body never appears under the results.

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
