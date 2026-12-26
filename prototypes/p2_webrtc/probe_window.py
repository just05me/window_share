#!/usr/bin/env python3
"""П2: окно для замера отклика.

Открывается на весь экран. Сверху бежит полоса, поэтому экран меняется на
каждом кадре и видео идёт с полной частотой. Середина окна меняет цвет
(чёрный и белый) на каждое слово «flip» во входном потоке (stdin).
Телефон посылает «касание», ноутбук пишет «flip», телефон ловит смену цвета
в середине кадра и считает время. Окно закрывается, когда stdin закрыт.

Запускает его `window-share p2-serve`; вручную: python3 probe_window.py
"""

import os
import sys
import time

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
gi.require_version("GLibUnix", "2.0")
from gi.repository import Gdk, Gio, GLib, GLibUnix, Gtk  # noqa: E402

CSS = """
.probe-black { background-color: #000000; }
.probe-white { background-color: #ffffff; }
"""


def main():
    app = Gtk.Application(application_id="io.github.just05me.windowshare.Probe",
                          flags=Gio.ApplicationFlags.NON_UNIQUE)

    def on_activate(application):
        provider = Gtk.CssProvider()
        provider.load_from_string(CSS)
        Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), provider,
                                                  Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
        window = Gtk.ApplicationWindow(application=application, title="window_share: замер отклика")
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        bar = Gtk.ProgressBar()
        area = Gtk.Box()
        area.set_vexpand(True)
        area.add_css_class("probe-black")
        box.append(bar)
        box.append(area)
        window.set_child(box)
        t0 = time.monotonic()
        ticks = {"n": 0, "since": t0}

        def tick(_widget, _clock):
            now = time.monotonic()
            bar.set_fraction(((now - t0) * 1.5) % 1.0)
            ticks["n"] += 1
            if now - ticks["since"] >= 2:
                # Для замеров: сколько кадров в секунду рисует само окно, его размер и фокус.
                print(f"Окно замера: {ticks['n'] / (now - ticks['since']):.1f} кадр/с, "
                      f"{window.get_width()}x{window.get_height()}, фокус: {window.is_active()}",
                      file=sys.stderr, flush=True)
                ticks["n"], ticks["since"] = 0, now
            return GLib.SOURCE_CONTINUE

        window.add_tick_callback(tick)
        state = {"white": False}

        def on_stdin(fd, condition):
            data = os.read(fd, 4096) if condition & GLib.IOCondition.IN else b""
            if not data:
                application.quit()
                return GLib.SOURCE_REMOVE
            for _ in range(data.count(b"flip")):
                state["white"] = not state["white"]
            area.remove_css_class("probe-white")
            area.remove_css_class("probe-black")
            area.add_css_class("probe-white" if state["white"] else "probe-black")
            return GLib.SOURCE_CONTINUE

        GLibUnix.fd_add_full(GLib.PRIORITY_HIGH, sys.stdin.fileno(),
                             GLib.IOCondition.IN | GLib.IOCondition.HUP | GLib.IOCondition.ERR, on_stdin)
        # WS_PROBE_WINDOWED=1: развёрнутое окно вместо полноэкранного (для сравнения в замерах).
        if os.environ.get("WS_PROBE_WINDOWED"):
            window.maximize()
        else:
            window.fullscreen()
        window.present()

    app.connect("activate", on_activate)
    app.run(None)


if __name__ == "__main__":
    main()
