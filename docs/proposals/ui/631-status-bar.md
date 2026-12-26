# Status bar: protect essential widgets and route overflow around display cutouts

[Issue #631 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/631) · [All UI proposals](./README.md) · [Kylver surfaces](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#kylver-surfaces)

The default harness clipped the clock to “Th” at 800 px. A stress run collapsed launcher, workspaces and clock at 640 px. In the notch scene the clock at x=681–817 falls inside x=610–830. The full Luau composition kept the clock and eight overflow items. Verify which paths ship before changing layout.

## Design comparison

At 640 px, the bar keeps the launcher, active workspace, clock and recording stop action visible. More Bar Items shows all eight entries, with focus on Indicators.

### Status bar with More Bar Items at 640 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Status bar with More Bar Items at 640 px — rounded corners, Inter](./images/631-bar-overflow-rounded.webp)](./images/631-bar-overflow-rounded.webp) | [![Status bar with More Bar Items at 640 px — square corners, FiraCode Nerd Font](./images/631-bar-overflow-square.webp)](./images/631-bar-overflow-square.webp) |

## Walkthrough and verification

Read the baseline strip from top to bottom: cutout, narrow default, stress configurations and full Luau composition. The fallback and production zone arrangements differ. Compare the same widths in both before classifying a defect. The study shows a single stop action and the effective input method; retain all overflow entries and keyboard return.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene bar-luau-full --fixture stress --size 640x480 --settle --snap ./ui-631.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Current harness layouts**

![Current harness layouts](./images/review/631-bar-widths.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-shell-ui/src/bar) · [Kylver verification guide](../../architecture/computer-use.md)
