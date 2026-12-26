# Monitor panel: separate everyday adjustments from display configuration

[Issue #638 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/638) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The panel combines display identity, brightness, Night Light, text size, scaling, resolution, refresh, rotation and arrangement. Frequent adjustments compete with configuration controls.

## Design comparison

Each display has its own brightness slider. A check marks the selected output, and Display details summarizes its port, resolution and refresh rate before expansion.

### Per-display brightness with advanced configuration collapsed

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Per-display brightness with advanced configuration collapsed — rounded corners, Inter](./images/638-monitor-panel-rounded.webp)](./images/638-monitor-panel-rounded.webp) | [![Per-display brightness with advanced configuration collapsed — square corners, FiraCode Nerd Font](./images/638-monitor-panel-square.webp)](./images/638-monitor-panel-square.webp) |

## Walkthrough and verification

Compare the current display, the other display and Night Light before expanding configuration. Check that names and brightness values remain attached to the right output. Exercise the rotation menu, scale, resolution and placement without changing physical displays.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene panel-monitor --fixture stress --size 320x540 --settle --snap ./ui-638.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Monitor controls in a compact panel**

![Monitor controls in a compact panel](./images/review/638-monitor-panel.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.monitor) · [Kylver verification guide](../../architecture/computer-use.md)
