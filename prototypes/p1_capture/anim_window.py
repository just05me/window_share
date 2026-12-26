#!/usr/bin/env python3
"""Небольшое окно с непрерывной анимацией для замеров захвата.

Пока окно открыто, экран меняется на каждом кадре, поэтому Mutter присылает
кадры с полной частотой. Окно закрывается само через --seconds секунд и не
реагирует на ввод. Рисование без cairo: полоса прогресса и текст со временем.

Запуск: python3 anim_window.py [--seconds 8]
"""

import argparse
import time

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gio, GLib, Gtk  # noqa: E402


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seconds", type=float, default=8)
    args = parser.parse_args()
    app = Gtk.Application(application_id="io.github.just05me.windowshare.Anim",
                          flags=Gio.ApplicationFlags.NON_UNIQUE)

    def on_activate(application):
        window = Gtk.ApplicationWindow(application=application, title="window_share: замер")
        window.set_default_size(480, 160)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=16)
        box.set_margin_top(24)
        box.set_margin_bottom(24)
        box.set_margin_start(24)
        box.set_margin_end(24)
        bar = Gtk.ProgressBar()
        label = Gtk.Label()
        box.append(bar)
        box.append(label)
        window.set_child(box)
        t0 = time.monotonic()

        def tick(_widget, _clock):
            t = time.monotonic() - t0
            bar.set_fraction((t * 1.5) % 1.0)
            label.set_text(f"window_share: замер, {t:6.3f} с")
            return GLib.SOURCE_CONTINUE

        window.add_tick_callback(tick)
        window.present()
        GLib.timeout_add(int(args.seconds * 1000), lambda: (application.quit(), False)[1])

    app.connect("activate", on_activate)
    app.run(None)


if __name__ == "__main__":
    main()
