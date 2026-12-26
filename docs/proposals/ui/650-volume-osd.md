# Volume OSD: label mute independently of the retained percentage

[Issue #650 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/650) · [All UI proposals](./README.md) · [Feedback and motion](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#feedback-and-motion)

The muted fixture still showed 65% and a filled track. A crossed speaker and softer color carried most of the state change.

## Design comparison

A crossed speaker and “Muted” show the current state. “Saved: 65%” and a striped track show the level that unmuting will restore.

### Muted volume indicator retaining the saved level

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Muted volume indicator retaining the saved level — rounded corners, Inter](./images/650-volume-osd-rounded.webp)](./images/650-volume-osd-rounded.webp) | [![Muted volume indicator retaining the saved level — square corners, FiraCode Nerd Font](./images/650-volume-osd-square.webp)](./images/650-volume-osd-square.webp) |

## Walkthrough and verification

The original capture shows 65% retained while muted. Keep that level for unmute and add an explicit muted status beside it. Compare zero, muted and audible states under both theme variants; verify that the transient OSD times out.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene hud-osd --fixture rich --size 1440x900 --settle --snap ./ui-650.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Muted volume OSD at 65%**

![Muted volume OSD at 65%](./images/review/650-volume-osd.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.osd) · [Kylver verification guide](../../architecture/computer-use.md)
