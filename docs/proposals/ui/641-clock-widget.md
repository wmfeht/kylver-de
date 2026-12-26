# Clock widget: make the full bar height clickable

[Issue #641 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/641) · [All UI proposals](./README.md) · [Horizontal and vertical alignment](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#horizontal-and-vertical-alignment)

In the full Luau scene the clock’s hit region occupied 15 px of a 30 px bar. At the same horizontal coordinate y=2 missed and y=15 opened the calendar.

## Design comparison

The clock’s highlight spans all 30 px of the bar. Its text stays centered, with the calendar directly below it.

### Calendar with the active clock highlighted across the bar height

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Calendar with the active clock highlighted across the bar height — rounded corners, Inter](./images/641-clock-widget-rounded.webp)](./images/641-clock-widget-rounded.webp) | [![Calendar with the active clock highlighted across the bar height — square corners, FiraCode Nerd Font](./images/641-clock-widget-square.webp)](./images/641-clock-widget-square.webp) |

## Walkthrough and verification

Compare the top pair of captures from the same horizontal coordinate at y=2 and y=15. Expand the interactive container independently of the text. The second review capture shows layout pressure cases; the separate clock-placement decision is tracked in [#631](./631-status-bar.md).

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene bar-luau-full --fixture rich --size 1440x900 --settle --snap ./ui-641.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (2)</summary>

**Clock (top) and Media (bottom): clicks at y=2 on the left and y=15 on the right**

![Clock (top) and Media (bottom): clicks at y=2 on the left and y=15 on the right](./images/review/640-media-clock-targets.webp)

**Current harness layouts**

![Current harness layouts](./images/review/631-bar-widths.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.clock) · [Kylver verification guide](../../architecture/computer-use.md)
