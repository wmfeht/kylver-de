#!/usr/bin/python3 -I
# SPDX-License-Identifier: MIT

import signal
import sys
import gi

gi.require_version("Gtk", "4.0")
from gi.repository import GLib, Gtk


def present(owner, label, activate):
    window = Gtk.Window(title="Shared", decorated=owner is None)
    if owner is not None:
        window.set_transient_for(owner)
        window.set_modal(True)
        window.set_default_size(320, 160)
    action = Gtk.Button(label=label)
    action.connect("clicked", lambda _: activate(window))
    window.set_child(action)
    window.present()
    action.grab_focus()
    return window


def select(dialog):
    def confirm(entry):
        root.set_title("Confirmed " + entry.get_text())
        dialog.destroy()

    entry = Gtk.Entry()
    entry.connect("activate", confirm)
    dialog.set_child(entry)
    entry.grab_focus()
    root.set_title("Selected")


def leaf(owner):
    root.set_title("Shared")
    present(owner, "Select", select)


def open_window(owner):
    if mode == "replace":
        owner.destroy()
        present(None, "Open", open_window)
    elif mode == "nested":
        present(owner, "Open", leaf)
    else:
        leaf(owner)
        if mode == "siblings":
            leaf(owner)


mode = sys.argv[1] if len(sys.argv) > 1 else "direct"
root = present(None, "Open", open_window)
if mode == "pending":
    root.get_display().flush()
    signal.pause()
GLib.MainLoop().run()
