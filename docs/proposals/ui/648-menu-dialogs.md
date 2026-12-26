# Menu dialogs: verify each variant with representative arguments

[Issue #648 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/648) · [All UI proposals](./README.md) · [Menus and dialogs](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#menus-and-dialogs)

The offline harness passed empty modal arguments. Select, confirmation, power and keybinding aliases showed generic Input, so those screens still need a representative walkthrough.

## Design comparison

Each dialog shows its own title, content and keyboard focus. The shutdown prompt explains the risk to unsaved work and focuses Cancel.

### Input, Select, Power, Keybindings and confirmation dialog examples

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Input, Select, Power, Keybindings and confirmation dialog examples — rounded corners, Inter](./images/648-menu-dialogs-rounded.webp)](./images/648-menu-dialogs-rounded.webp) | [![Input, Select, Power, Keybindings and confirmation dialog examples — square corners, FiraCode Nerd Font](./images/648-menu-dialogs-square.webp)](./images/648-menu-dialogs-square.webp) |

## Walkthrough and verification

The reference is the generic Input fallback only. `open_extension_modal` currently supplies empty arguments. Check explicit payloads with a fake action sink for Select, Confirm, Power and Keybindings, including overflow and cancel paths. Do not trigger live power actions.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --open-modal kylver.menu-dialog --fixture rich --size 1440x900 --settle --snap ./ui-648.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Generic Input rendered by the harness**

![Generic Input rendered by the harness](./images/review/648-menu-dialogs.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.menu-dialog) · [Kylver verification guide](../../architecture/computer-use.md)
