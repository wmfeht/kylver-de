# Audio panel: keep the active device readable at compact widths

[Issue #632 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/632) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

At 320 px the output name competes with the Active badge, and the muted state is repeated in several controls. The active device and saved volume should remain identifiable.

## Design comparison

A check marks the active output beside its two-line name. Unmute stays separate from the saved 100% level, with the microphone and both app streams visible below.

### Active output, saved volume and input controls at 320 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Active output, saved volume and input controls at 320 px — rounded corners, Inter](./images/632-audio-panel-rounded.webp)](./images/632-audio-panel-rounded.webp) | [![Active output, saved volume and input controls at 320 px — square corners, FiraCode Nerd Font](./images/632-audio-panel-square.webp)](./images/632-audio-panel-square.webp) |

## Walkthrough and verification

At 320 px, switch outputs, unmute and scroll to the final app stream. Verify each device retains its own level. Compare [Audio Settings](./625-audio-settings.md) and the [OSD](./650-volume-osd.md) with the same device selected.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene panel-audio --fixture stress --size 320x540 --settle --snap ./ui-632.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Active output and muted state at 320 px**

![Active output and muted state at 320 px](./images/review/632-audio-panel.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.audio) · [Kylver verification guide](../../architecture/computer-use.md)
