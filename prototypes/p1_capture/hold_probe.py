#!/usr/bin/env python3
"""П1, часть 3: почему кодировщик VA держит 2 кадра, пришедших из PipeWire.

Живой захват через Mutter -> videoconvert (NV12) -> appsink. Каждый кадр
перекладывается в новый буфер и подаётся в отдельный конвейер с vah264enc.
К новому буферу добавляется только одна часть исходного: метки времени,
флаги или метаданные. Если кодировщик снова начинает держать кадры, виновата
эта часть. На время замера открывается окно с анимацией (anim_window.py).

Запуск: python3 hold_probe.py [--seconds 4]
"""

import argparse
import collections
import os
import statistics
import subprocess
import sys
import time

import gi

gi.require_version("Gst", "1.0")
from gi.repository import Gio, GLib, Gst  # noqa: E402

import capture_probe as cp  # noqa: E402

ENC = cp.VME_CBR


def clean(buf):
    ok, info = buf.map(Gst.MapFlags.READ)
    data = bytes(info.data)
    buf.unmap(info)
    new = Gst.Buffer.new_allocate(None, len(data), None)
    new.fill(0, data)
    return new


def with_part(flags):
    def make(buf):
        new = clean(buf)
        Gst.Buffer.copy_into(new, buf, flags, 0, buf.get_size())
        return new
    return make


VARIANTS = {
    "только картинка": clean,
    "+ метки времени": with_part(Gst.BufferCopyFlags.TIMESTAMPS),
    "+ флаги": with_part(Gst.BufferCopyFlags.FLAGS),
    "+ метаданные": with_part(Gst.BufferCopyFlags.META),
    "всё, как пришло": lambda buf: buf.copy_deep(),
}


def run(bus, connector, label, make, seconds):
    enc_p = Gst.parse_launch(f"appsrc name=src is-live=true format=time do-timestamp=true ! {ENC} name=enc ! "
                             "fakesink sync=false")
    src, enc = enc_p.get_by_name("src"), enc_p.get_by_name("enc")
    cnt, queue, lat, metas = {"in": 0, "out": 0}, collections.deque(), [], collections.Counter()

    def on_in(_pad, _info):
        cnt["in"] += 1
        queue.append(time.perf_counter_ns())
        return Gst.PadProbeReturn.OK

    def on_out(_pad, _info):
        cnt["out"] += 1
        if queue:
            lat.append((time.perf_counter_ns() - queue.popleft()) / 1e6)
        return Gst.PadProbeReturn.OK

    enc.get_static_pad("sink").add_probe(Gst.PadProbeType.BUFFER, on_in)
    enc.get_static_pad("src").add_probe(Gst.PadProbeType.BUFFER, on_out)

    def on_sample(sink):
        sample = sink.emit("pull-sample")
        buf = sample.get_buffer()
        if src.get_property("caps") is None:
            src.set_property("caps", sample.get_caps())
            enc_p.set_state(Gst.State.PLAYING)
        src.emit("push-buffer", make(buf))
        return Gst.FlowReturn.OK

    loop, st = GLib.MainLoop(), {}
    session = cp.call(bus, cp.SC, "/org/gnome/Mutter/ScreenCast", cp.SC, "CreateSession",
                      GLib.Variant("(a{sv})", ({},)), "(o)").unpack()[0]
    stream = cp.call(bus, cp.SC, session, cp.SC + ".Session", "RecordMonitor",
                     GLib.Variant("(sa{sv})", (connector, {"cursor-mode": GLib.Variant("u", 2)})),
                     "(o)").unpack()[0]

    def on_added(_c, _s, _p, _i, _sig, params, _d):
        pipeline = Gst.parse_launch(f"pipewiresrc path={params.unpack()[0]} do-timestamp=true ! "
                                    "videoconvert n-threads=4 ! video/x-raw,format=NV12 ! "
                                    "appsink name=sink emit-signals=true sync=false")
        pipeline.get_by_name("sink").connect("new-sample", on_sample)
        st["p"] = pipeline
        pipeline.set_state(Gst.State.PLAYING)

    bus.signal_subscribe(None, cp.SC + ".Stream", "PipeWireStreamAdded", stream, None,
                         Gio.DBusSignalFlags.NONE, on_added, None)
    cp.call(bus, cp.SC, session, cp.SC + ".Session", "Start")
    GLib.timeout_add(int(seconds * 1000), loop.quit)
    loop.run()
    inflight = cnt["in"] - cnt["out"]
    if "p" in st:
        st["p"].set_state(Gst.State.NULL)
    enc_p.set_state(Gst.State.NULL)
    cp.call(bus, cp.SC, session, cp.SC + ".Session", "Stop")
    median = f"{statistics.median(lat):.1f} мс" if lat else "нет кадров"
    print(f"{label:<18} кадров {cnt['out']:>4}, внутри кодировщика {inflight}, задержка медиана {median}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seconds", type=float, default=4)
    args = parser.parse_args()
    Gst.init(None)
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    connector = cp.primary_connector(bus)
    here = os.path.dirname(os.path.abspath(__file__))
    anim = subprocess.Popen([sys.executable, os.path.join(here, "anim_window.py"),
                             "--seconds", str(len(VARIANTS) * (args.seconds + 1) + 3)])
    time.sleep(1.0)
    try:
        for label, make in VARIANTS.items():
            run(bus, connector, label, make, args.seconds)
    finally:
        anim.terminate()
        anim.wait()


if __name__ == "__main__":
    main()
