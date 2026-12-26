# Bar settings: explain or disable the shadow override when inheritance is active

[Issue #617 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/617) · [All UI proposals](./README.md)

Enable Inherit decoration shadow & glow. Apply glow to bar is disabled, but Apply shadow to bar remains editable while its help says it is overridden.

## Design comparison

### Inherited bar effects with saved overrides disabled

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Inherited bar effects with saved overrides disabled — rounded corners, Inter](./images/617-bar-effects-rounded.webp)](./images/617-bar-effects-rounded.webp) | [![Inherited bar effects with saved overrides disabled — square corners, FiraCode Nerd Font](./images/617-bar-effects-square.webp)](./images/617-bar-effects-square.webp) |

## Walkthrough and verification

With inheritance active, compare the disabled Glow row with the editable Shadow row immediately below it. Turn inheritance off and back on, then open the same option from Appearance. Keep the stored override separate from the effective value. The widget editor is tracked in [#616](./616-bar-widgets.md).

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Current inherited effects**

![Current inherited effects](./images/review/617-inheritance.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/bar/options.rs) · [Kylver verification guide](../../architecture/computer-use.md)
