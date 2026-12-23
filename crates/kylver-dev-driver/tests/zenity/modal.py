#!/usr/bin/python3 -I
# SPDX-License-Identifier: MIT

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import GLib, Gtk


def open_dialog(_):
    parent.set_title("Shared")
    dialog = Gtk.Window(title="Shared", decorated=False)
    dialog.set_transient_for(parent)
    dialog.set_modal(True)
    dialog.set_default_size(320, 160)
    action = Gtk.Button(label="Select")
    dialog.set_child(action)

    def confirm(entry):
        parent.set_title("Confirmed " + entry.get_text())
        dialog.destroy()

    def select(_):
        entry = Gtk.Entry()
        entry.connect("activate", confirm)
        dialog.set_child(entry)
        entry.grab_focus()
        parent.set_title("Selected")

    action.connect("clicked", select)
    dialog.present()
    action.grab_focus()


parent = Gtk.Window(title="Shared")
opener = Gtk.Button(label="Open")
opener.connect("clicked", open_dialog)
parent.set_child(opener)
parent.present()
opener.grab_focus()
GLib.MainLoop().run()
