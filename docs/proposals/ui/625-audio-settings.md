# Audio settings: distinguish mute from saved level across device changes

[Issue #625 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/625) · [All UI proposals](./README.md) · [Horizontal and vertical alignment](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#horizontal-and-vertical-alignment)

The walkthrough covered output switching, mute, microphone level and the app mixer. Review clarity when a muted device still has a nonzero saved volume.

## Design comparison

Built-in Speakers keeps its saved 65% volume while muted. The live microphone meter lights up from green through yellow to red against the theme’s darkest background. The peak reading stays visible beside it.

Use the darkest background color from the active theme at full opacity. Light the segments from left to right, keeping the lower bands lit as the peak rises. Leave unlit segments neutral. The input volume slider controls gain; the meter reports the live signal.

### Muted speakers with the saved level and microphone meter still visible

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Muted speakers with the saved level and microphone meter still visible — rounded corners, Inter](https://github.com/wmfeht/kylver-de/raw/a1a49bad35ebb7a9c70a987d3679ccc725c8e05c/docs/proposals/ui/images/625-audio-settings-rounded.webp)](./images/625-audio-settings-rounded.webp) | [![Muted speakers with the saved level and microphone meter still visible — square corners, FiraCode Nerd Font](https://github.com/wmfeht/kylver-de/raw/a1a49bad35ebb7a9c70a987d3679ccc725c8e05c/docs/proposals/ui/images/625-audio-settings-square.webp)](./images/625-audio-settings-square.webp) |

## Walkthrough and verification

Mute a nonzero output in a disposable fixture and compare the mixer, the shell panel ([#632](./632-audio-panel.md)) and the volume OSD ([#650](./650-volume-osd.md)). Check the microphone meter while muted and switch outputs before returning. Only the UI state and fixture behavior were reviewed.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (2)</summary>

**Muted output, microphone level and mixer**

![Muted output, microphone level and mixer](./images/review/625-audio-settings.webp)

**Muted volume OSD at 65%**

![Muted volume OSD at 65%](./images/review/650-volume-osd.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/audio.rs) · [Kylver verification guide](../../architecture/computer-use.md)
