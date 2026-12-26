# Bluetooth panel: give long device names space above connection actions

[Issue #639 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/639) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

In the 320 px stress fixture, MX Master 3S and Sony WH-1000XM5 Studio Edition appear as “MX Ma…” and “Sony W…”. Battery and Disconnect compete with the names.

## Design comparison

The long headphone name wraps above the battery level and Disconnect button. Both device names stay visible alongside the Paired and Available sections during a scan.

### Bluetooth panel with a wrapped device name at 320 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Bluetooth panel with a wrapped device name at 320 px — rounded corners, Inter](./images/639-bluetooth-panel-rounded.webp)](./images/639-bluetooth-panel-rounded.webp) | [![Bluetooth panel with a wrapped device name at 320 px — square corners, FiraCode Nerd Font](./images/639-bluetooth-panel-square.webp)](./images/639-bluetooth-panel-square.webp) |

## Walkthrough and verification

The two devices are MX Master 3S (64%) and Sony WH-1000XM5 Studio Edition (18%). Let identity wrap before moving Disconnect to a second line. Keep Paired and Available reachable through disclosures and retain scan controls. Compare the Settings confirmation in [#627](./627-bluetooth-settings.md).

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene panel-bluetooth --fixture stress --size 320x540 --settle --snap ./ui-639.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Current Bluetooth panel**

![Current Bluetooth panel](./images/review/639-bluetooth-panel.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.bluetooth) · [Kylver verification guide](../../architecture/computer-use.md)
