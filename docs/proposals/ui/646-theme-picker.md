# Theme picker: make search and carousel navigation discoverable

[Issue #646 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/646) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The default carousel displayed seven dots without a visible search hint. Typing `dark` successfully filtered to two themes; the capability is hard to discover.

## Design comparison

The search field is visible before typing. “dark” narrows seven themes to two. Esc clears the query first and cancels the picker when empty.

### Theme picker before and after filtering for dark themes

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Theme picker before and after filtering for dark themes — rounded corners, Inter](./images/646-theme-picker-rounded.webp)](./images/646-theme-picker-rounded.webp) | [![Theme picker before and after filtering for dark themes — square corners, FiraCode Nerd Font](./images/646-theme-picker-square.webp)](./images/646-theme-picker-square.webp) |

## Walkthrough and verification

Compare the seven-dot carousel with the two remaining matches after typing `dark`. Show the search affordance and navigation keys before input. Keep the selected theme, query, removal confirmation and cancellation distinct.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene modal-theme-picker --fixture rich --size 1440x900 --settle --snap ./ui-646.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (2)</summary>

**Theme carousel before typing**

![Theme carousel before typing](./images/review/646-theme-picker.webp)

**Theme carousel after typing dark**

![Theme carousel after typing dark](./images/review/646-theme-picker-filter.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.theme-picker) · [Kylver verification guide](../../architecture/computer-use.md)
