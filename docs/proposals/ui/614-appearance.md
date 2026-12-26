# Appearance: remove repeated transparency help and clarify inherited effects

[Issue #614 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/614) · [All UI proposals](./README.md)

Search `hdr` from Appearance and expand Per-application transparency rules. The heading and description repeat in the expanded content. Appearance also links to shadow settings owned by Bar. Preserve the single editor from [#409](https://github.com/wmfeht/kylver-de/issues/409).

## Design comparison

### Appearance with one transparency disclosure and a link to inherited bar effects

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Appearance with one transparency disclosure and a link to inherited bar effects — rounded corners, Inter](./images/614-appearance-rounded.webp)](./images/614-appearance-rounded.webp) | [![Appearance with one transparency disclosure and a link to inherited bar effects — square corners, FiraCode Nerd Font](./images/614-appearance-square.webp)](./images/614-appearance-square.webp) |

## Walkthrough and verification

The screenshot shows the duplicated content under the page matches. Keep one description with the disclosure and expose the rule count once. Search ranking belongs to [#613](./613-settings-search.md). Use the inherited Bar state in the second review capture to check the link back to the controlling editor ([#617](./617-bar-effects.md)).

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (2)</summary>

**HDR search from Appearance**

![HDR search from Appearance](./images/review/613-hdr-results.webp)

**Current inherited effects**

![Current inherited effects](./images/review/617-inheritance.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/appearance.rs) · [Kylver verification guide](../../architecture/computer-use.md)
