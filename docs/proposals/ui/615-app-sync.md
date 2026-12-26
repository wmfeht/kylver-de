# App Sync: offer one Customize Reducer action per target

[Issue #615 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/615) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

Open the btop drawer in the offline fixture. A target without a settings schema offers Customize Reducer under both Target actions and No declarative settings. Both open the same editor. The sync error in the image is fixture data.

## Design comparison

The btop drawer offers Customize Reducer once under Advanced. A failed sync stays visible above the form while the footer keeps Revert, Preview Diff and Sync Now in place.

### App Sync with one Customize Reducer action

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![App Sync with one Customize Reducer action — rounded corners, Inter](./images/615-app-sync-rounded.webp)](./images/615-app-sync-rounded.webp) | [![App Sync with one Customize Reducer action — square corners, FiraCode Nerd Font](./images/615-app-sync-square.webp)](./images/615-app-sync-square.webp) |

## Walkthrough and verification

Keep a single **Advanced → Customize Reducer** entry beside the target’s settings. Separate the error from the action row; keep Revert, Preview Diff and Sync Now in a stable order and preserve conflict handling. Check `pages/app_sync/preview.rs` for the ignored row wrap warning. Compare the schema-free btop target with a target that has settings.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Current btop drawer**

![Current btop drawer](./images/review/615-btop.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/app_sync/detail.rs) · [Kylver verification guide](../../architecture/computer-use.md)
