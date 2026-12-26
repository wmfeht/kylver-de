# Recording HUD: maintain a visible boundary on varied backgrounds

[Issue #651 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/651) · [All UI proposals](./README.md) · [Color and contrast](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#color-and-contrast)

The 1 px recording perimeter measured about 1.75:1 against one fixture background. The corner brackets were much clearer. This is a single sample; verify additional backgrounds.

## Design comparison

Two contrasting strokes trace the recording region across light and dark content. The strokes and heavier corner marks stay outside the captured area.

### Recording region with a double boundary against light and dark content

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Recording region with a double boundary against light and dark content — rounded corners, Inter](./images/651-recording-hud-rounded.webp)](./images/651-recording-hud-rounded.webp) | [![Recording region with a double boundary against light and dark content — square corners, FiraCode Nerd Font](./images/651-recording-hud-square.webp)](./images/651-recording-hud-square.webp) |

## Walkthrough and verification

The test region was 1120×680. Against this fixture background the thin perimeter measured about 1.75:1 versus about 5.12:1 for the corners. Compare a contrasting second stroke with a stronger single stroke after the transient OSD disappears. The fixture exercised visual feedback only.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene recording --fixture recording --size 1440x900 --settle --snap ./ui-651.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Recording perimeter over the fixture desktop**

![Recording perimeter over the fixture desktop](./images/review/651-recording-hud.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-shell-ui/src/capture_hud.rs) · [Kylver verification guide](../../architecture/computer-use.md)
