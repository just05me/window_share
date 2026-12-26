#!/usr/bin/env python3
"""Окно с полем текста для проверки ввода.

Печатает всё содержимое поля после каждого изменения (строки "TEXT:..."),
по сигналу SIGUSR1 очищает поле.
"""
import os
import signal

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gio, GLib, Gtk  # noqa: E402


def on_activate(app):
    win = Gtk.ApplicationWindow(application=app, title="Проверка ввода")
    win.set_default_size(900, 500)
    view = Gtk.TextView()
    buf = view.get_buffer()

    def changed(b):
        text = b.get_text(b.get_start_iter(), b.get_end_iter(), True)
        print("TEXT:" + text.replace("\n", "\\n"), flush=True)

    def clear():
        buf.set_text("")
        return GLib.SOURCE_CONTINUE

    buf.connect("changed", changed)
    GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGUSR1, clear)
    win.set_child(view)
    win.present()
    view.grab_focus()
    print(f"READY {os.getpid()}", flush=True)


# NON_UNIQUE: каждое окно само по себе, даже если прошлое ещё не закрылось.
app = Gtk.Application(application_id="io.github.just05me.WindowShare.InputTest", flags=Gio.ApplicationFlags.NON_UNIQUE)
app.connect("activate", on_activate)
app.run([])
