# Capture panel: fit recording metadata and Stop at 320 px

[Issue #637 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/637) · [All UI proposals](./README.md) · [Feedback and motion](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#feedback-and-motion)

At 320 px, System + Microphone extends about 10 px beyond the active recording card. The distinct current and next-recording states introduced in [#395](https://github.com/wmfeht/kylver-de/issues/395) should remain clear.

## Design comparison

Elapsed time, video format and current audio sit above a full-width Stop recording button. The next recording’s defaults and the two screenshot actions stay separate.

### Active recording and next-recording settings at 320 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Active recording and next-recording settings at 320 px — rounded corners, Inter](./images/637-capture-panel-rounded.webp)](./images/637-capture-panel-rounded.webp) | [![Active recording and next-recording settings at 320 px — square corners, FiraCode Nerd Font](./images/637-capture-panel-square.webp)](./images/637-capture-panel-square.webp) |

### Region capture before a selection is made

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Region capture before a selection is made — rounded corners, Inter](./images/652-capture-overlay-rounded.webp)](./images/652-capture-overlay-rounded.webp) | [![Region capture before a selection is made — square corners, FiraCode Nerd Font](./images/652-capture-overlay-square.webp)](./images/652-capture-overlay-square.webp) |

## Walkthrough and verification

Keep recording time, dimensions, frame rate and current audio stacked together. Expose the entire Stop action. Preserve screenshot access; distinguish next-recording defaults from current audio. The separate capture toolbar design in [#652](./652-capture-overlay.md) illustrates the scope choice before recording starts.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene panel-capture --fixture stress --size 320x540 --settle --snap ./ui-637.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Current capture panel**

![Current capture panel](./images/review/637-capture-panel.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.capture) · [Kylver verification guide](../../architecture/computer-use.md)
