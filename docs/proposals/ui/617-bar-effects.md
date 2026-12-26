# Bar settings: explain or disable the shadow override when inheritance is active

[Issue #617 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/617) · [All UI proposals](./README.md) · [Settings](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#settings)

Enable Inherit decoration shadow & glow. Apply glow to bar is disabled, but Apply shadow to bar remains editable while its help says it is overridden.

## Design comparison

Default turns glow off and shadow on. The locked switches show those values. The labels below each setting show what will return when inheritance is turned off: glow on and shadow off.

### Inherited bar effects with saved overrides shown separately

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Inherited bar effects with saved overrides shown separately — rounded corners, Inter](./images/617-bar-effects-rounded.webp)](./images/617-bar-effects-rounded.webp) | [![Inherited bar effects with saved overrides shown separately — square corners, FiraCode Nerd Font](./images/617-bar-effects-square.webp)](./images/617-bar-effects-square.webp) |

## Walkthrough and verification

In the original capture, only Glow is disabled. Check both rows with inheritance on, then turn it off and back on with saved values that differ from Default. Follow the Appearance link in both directions. For widget placement see [#616](./616-bar-widgets.md).

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Current inherited effects**

![Current inherited effects](./images/review/617-inheritance.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/bar/options.rs) · [Kylver verification guide](../../architecture/computer-use.md)
