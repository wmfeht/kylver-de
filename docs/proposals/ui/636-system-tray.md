# System tray: verify focus and return through nested menus and overflow

[Issue #636 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/636) · [All UI proposals](./README.md) · [Feedback and motion](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#feedback-and-motion)

The harness exercised tray expansion and overflow navigation. Review the path through tray submenus, particularly on short outputs. This is a verification task, not a confirmed menu regression.

## Design comparison

Dropbox stays selected while a focus ring marks “1 hour” under Pause syncing. The footer shows where Esc and Left return.

### Tray submenu with a focused duration and keyboard return hints

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Tray submenu with a focused duration and keyboard return hints — rounded corners, Inter](./images/636-system-tray-rounded.webp)](./images/636-system-tray-rounded.webp) | [![Tray submenu with a focused duration and keyboard return hints — square corners, FiraCode Nerd Font](./images/636-system-tray-square.webp)](./images/636-system-tray-square.webp) |

## Walkthrough and verification

Open the tray through the bar and More Bar Items. Move into a nested application menu, dismiss one level, then return to the original bar item. The original capture shows the expanded fixture tray; use a mock tray application to check submenu behavior.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene panel-tray --fixture stress --size 1440x900 --settle --snap ./ui-636.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Expanded system tray in the stress fixture**

![Expanded system tray in the stress fixture](./images/review/636-system-tray.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.tray) · [Kylver verification guide](../../architecture/computer-use.md)
