# Media widget: expand its hit area and handle missing players

[Issue #640 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/640) · [All UI proposals](./README.md) · [Horizontal and vertical alignment](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#horizontal-and-vertical-alignment)

On a 30 px Luau bar the Media target was 15 px tall. Clicking at y=2 missed while y=15 opened the panel. Forcing the minimal media scene also produced an empty panel layer; verify whether users can reach it.

## Design comparison

The active track spans the full bar height. The panel shows the track title and artist, with separate Playing and Paused labels for the available sources.

### Media panel and full-height active track in the bar

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Media panel and full-height active track in the bar — rounded corners, Inter](./images/640-media-widget-rounded.webp)](./images/640-media-widget-rounded.webp) | [![Media panel and full-height active track in the bar — square corners, FiraCode Nerd Font](./images/640-media-widget-square.webp)](./images/640-media-widget-square.webp) |

### Status bar with More Bar Items at 640 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Status bar with More Bar Items at 640 px — rounded corners, Inter](./images/631-bar-overflow-rounded.webp)](./images/631-bar-overflow-rounded.webp) | [![Status bar with More Bar Items at 640 px — square corners, FiraCode Nerd Font](./images/631-bar-overflow-square.webp)](./images/631-bar-overflow-square.webp) |

## Walkthrough and verification

The lower pair of review captures shows the same horizontal coordinate near the edge and at the center. Keep hit testing across the full bar thickness. The compact bar study illustrates where a long track can move into overflow. Also force the minimal panel and check whether a real user can reach the empty layer.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene bar-luau-full --fixture rich --size 1440x900 --settle --snap ./ui-640.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Clock (top) and Media (bottom): clicks at y=2 on the left and y=15 on the right**

![Clock (top) and Media (bottom): clicks at y=2 on the left and y=15 on the right](./images/review/640-media-clock-targets.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.media) · [Kylver verification guide](../../architecture/computer-use.md)
