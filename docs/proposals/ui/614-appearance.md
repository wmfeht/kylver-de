# Appearance: remove repeated transparency help and clarify inherited effects

[Issue #614 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/614) · [All UI proposals](./README.md) · [Settings](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#settings)

Search `hdr` from Appearance and expand Per-application transparency rules. The heading and description repeat in the expanded content. Appearance also links to shadow settings owned by Bar. Preserve the single editor from [#409](https://github.com/wmfeht/kylver-de/issues/409).

## Design comparison

After opening a result, Back to results preserves the search. One disclosure explains transparency rules and offers Add App Rule. Shadow and glow show their inherited values with a link to Bar.

### Appearance with one transparency disclosure and a link to inherited bar effects

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Appearance with one transparency disclosure and a link to inherited bar effects — rounded corners, Inter](./images/614-appearance-rounded.webp)](./images/614-appearance-rounded.webp) | [![Appearance with one transparency disclosure and a link to inherited bar effects — square corners, FiraCode Nerd Font](./images/614-appearance-square.webp)](./images/614-appearance-square.webp) |

## Walkthrough and verification

Search `hdr`, open Appearance, and expand the rule disclosure. Repeat after clearing the query. Check the return path to [search](./613-settings-search.md) and the inherited values against the [Bar editor](./617-bar-effects.md).

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (2)</summary>

**HDR search from Appearance**

![HDR search from Appearance](./images/review/613-hdr-results.webp)

**Current inherited effects**

![Current inherited effects](./images/review/617-inheritance.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/appearance.rs) · [Kylver verification guide](../../architecture/computer-use.md)
