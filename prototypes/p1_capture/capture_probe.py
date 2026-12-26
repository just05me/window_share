#!/usr/bin/env python3
"""П1, часть 2: захват экрана через D-Bus API Mutter без окна-разрешения.

Создаёт сеанс org.gnome.Mutter.ScreenCast, записывает основной монитор
(курсор передаётся метаданными, отдельно от картинки), получает поток
PipeWire и пропускает его через перевод цвета и кодировщик H.264.
Картинка никуда не сохраняется: кадры только считаются и выбрасываются.

Mutter присылает кадр, только когда на экране что-то меняется. С ключом
--animate на время замера открывается небольшое окно с анимацией
(anim_window.py), и кадры идут с полной частотой.

Пока идёт замер, GNOME показывает в верхней панели значок трансляции экрана.

Варианты пути (--path):
  cpu+lp      videoconvert на процессоре, vah264lpenc (cqp)
  gpu+cbr     vapostproc на видеокарте, vah264enc с постоянным битрейтом
  dmabuf+cbr  кадр от Mutter сразу в видеопамяти (DMA-BUF), vapostproc, vah264enc
  x264        videoconvert и x264enc на процессоре
vapostproc и vah264enc есть только с несвободным драйвером intel-media-va-driver-non-free.

Запуск: python3 capture_probe.py [--seconds 6] [--path dmabuf+cbr] [--animate] [--verbose]
"""

import argparse
import collections
import os
import resource
import statistics
import subprocess
import sys
import time

import gi

gi.require_version("Gst", "1.0")
from gi.repository import Gio, GLib, Gst  # noqa: E402

SC = "org.gnome.Mutter.ScreenCast"
DC = "org.gnome.Mutter.DisplayConfig"
LP_CQP = "vah264lpenc rate-control=cqp qpi=24 qpp=26 key-int-max=600 b-frames=0 ref-frames=1 target-usage=7"
VME_CBR = "vah264enc rate-control=cbr bitrate=12000 cpb-size=2000 key-int-max=600 b-frames=0 ref-frames=1 target-usage=7"
GPU_NV12 = "vapostproc ! video/x-raw(memory:VAMemory),format=NV12"
# Путь: (ограничение формата сразу после pipewiresrc, перевод цвета и кодировщик).
PATHS = {
    "cpu+lp": ("", f"videoconvert n-threads=4 ! video/x-raw,format=NV12 ! {LP_CQP}"),
    "gpu+cbr": ("video/x-raw ! ", f"{GPU_NV12} ! {VME_CBR}"),
    "dmabuf+cbr": ("video/x-raw(memory:DMABuf) ! ", f"{GPU_NV12} ! {VME_CBR}"),
    "x264": ("", "videoconvert n-threads=4 ! video/x-raw,format=I420 ! "
                 "x264enc tune=zerolatency speed-preset=ultrafast bitrate=12000 key-int-max=600 bframes=0"),
}


def call(bus, name, path, iface, method, args=None, reply=None):
    reply_type = GLib.VariantType.new(reply) if reply else None
    return bus.call_sync(name, path, iface, method, args, reply_type, Gio.DBusCallFlags.NONE, -1, None)


def primary_connector(bus):
    state = call(
        bus, DC, "/org/gnome/Mutter/DisplayConfig", DC, "GetCurrentState",
        reply="(ua((ssss)a(siiddada{sv})a{sv})a(iiduba(ssss)a{sv})a{sv})",
    ).unpack()
    _serial, monitors, logical, _props = state
    for _x, _y, _scale, _transform, primary, mons, _lprops in logical:
        if primary and mons:
            return mons[0][0]
    return monitors[0][0][0]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seconds", type=float, default=6)
    parser.add_argument("--path", choices=list(PATHS), default="dmabuf+cbr")
    parser.add_argument("--animate", action="store_true", help="открыть окно с анимацией на время замера")
    parser.add_argument("--verbose", action="store_true", help="показать задержку каждого кадра")
    args = parser.parse_args()
    Gst.init(None)
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    loop = GLib.MainLoop()

    anim = None
    if args.animate:
        here = os.path.dirname(os.path.abspath(__file__))
        anim = subprocess.Popen([sys.executable, os.path.join(here, "anim_window.py"),
                                 "--seconds", str(args.seconds + 3)])
        time.sleep(1.0)

    connector = primary_connector(bus)
    t_create = time.perf_counter_ns()
    session = call(bus, SC, "/org/gnome/Mutter/ScreenCast", SC, "CreateSession",
                   GLib.Variant("(a{sv})", ({},)), "(o)").unpack()[0]
    stream = call(bus, SC, session, SC + ".Session", "RecordMonitor",
                  GLib.Variant("(sa{sv})", (connector, {"cursor-mode": GLib.Variant("u", 2)})),
                  "(o)").unpack()[0]

    st = {"pipeline": None, "first": None, "frames": 0, "enc_in": 0, "caps": None, "error": None,
          "node": None, "ru0": None}
    # Кадры сопоставляются по порядку: кодировщик сдвигает метки времени на 1000 часов.
    src_out, enc_in = collections.deque(), collections.deque()
    encode_ms, pipeline_ms = [], []

    def on_src_out(_pad, _info):
        src_out.append(time.perf_counter_ns())
        return Gst.PadProbeReturn.OK

    def on_enc_in(_pad, _info):
        st["enc_in"] += 1
        enc_in.append(time.perf_counter_ns())
        return Gst.PadProbeReturn.OK

    def on_enc_out(_pad, _info):
        now = time.perf_counter_ns()
        if st["first"] is None:
            st["first"] = now
            st["ru0"] = resource.getrusage(resource.RUSAGE_SELF)
        st["frames"] += 1
        if enc_in:
            encode_ms.append((now - enc_in.popleft()) / 1e6)
        if src_out:
            pipeline_ms.append((now - src_out.popleft()) / 1e6)
        return Gst.PadProbeReturn.OK

    def on_caps(_pad, info):
        event = info.get_event()
        if event.type == Gst.EventType.CAPS:
            st["caps"] = event.parse_caps().to_string()
        return Gst.PadProbeReturn.OK

    def on_message(_bus, msg):
        if msg.type == Gst.MessageType.ERROR:
            err, dbg = msg.parse_error()
            st["error"] = f"{err.message} ({dbg.splitlines()[0] if dbg else ''})"
            loop.quit()

    def on_stream_added(_conn, _sender, _path, _iface, _signal, params, _data):
        node = params.unpack()[0]
        st["node"] = node
        src_caps, tail = PATHS[args.path]
        # Кодировщик стоит в конце tail, поэтому " name=enc" достаётся именно ему.
        desc = (f"pipewiresrc name=src path={node} do-timestamp=true ! {src_caps}"
                f"{tail} name=enc ! h264parse ! fakesink sync=false")
        try:
            pipeline = Gst.parse_launch(desc)
        except GLib.Error as err:
            st["error"] = err.message
            loop.quit()
            return
        st["pipeline"] = pipeline
        src_pad = pipeline.get_by_name("src").get_static_pad("src")
        src_pad.add_probe(Gst.PadProbeType.EVENT_DOWNSTREAM, on_caps)
        src_pad.add_probe(Gst.PadProbeType.BUFFER, on_src_out)
        enc = pipeline.get_by_name("enc")
        enc.get_static_pad("sink").add_probe(Gst.PadProbeType.BUFFER, on_enc_in)
        enc.get_static_pad("src").add_probe(Gst.PadProbeType.BUFFER, on_enc_out)
        gst_bus = pipeline.get_bus()
        gst_bus.add_signal_watch()
        gst_bus.connect("message", on_message)
        pipeline.set_state(Gst.State.PLAYING)

    bus.signal_subscribe(None, SC + ".Stream", "PipeWireStreamAdded", stream, None,
                         Gio.DBusSignalFlags.NONE, on_stream_added, None)
    call(bus, SC, session, SC + ".Session", "Start")
    GLib.timeout_add(int(args.seconds * 1000), loop.quit)
    loop.run()
    t_end, ru1 = time.perf_counter_ns(), resource.getrusage(resource.RUSAGE_SELF)

    inflight = st["enc_in"] - st["frames"]
    if st["pipeline"]:
        st["pipeline"].set_state(Gst.State.NULL)
    try:
        call(bus, SC, session, SC + ".Session", "Stop")
    except GLib.Error:
        pass
    if anim:
        anim.terminate()
        anim.wait()

    print(f"Монитор: {connector}, узел PipeWire: {st['node']}, путь: {args.path}")
    print(f"Формат от Mutter: {st['caps']}")
    if st["error"]:
        print(f"Ошибка: {st['error']}")
    if st["first"]:
        active = (t_end - st["first"]) / 1e9
        cpu = (ru1.ru_utime - st["ru0"].ru_utime) + (ru1.ru_stime - st["ru0"].ru_stime)
        print(f"От создания сеанса до первого сжатого кадра: {(st['first'] - t_create) / 1e6:.0f} мс")
        print(f"Кадров: {st['frames']} за {active:.1f} с ({st['frames'] / active:.1f} кадр/с), "
              f"ЦП: {cpu / active * 100:.0f} % одного ядра, внутри кодировщика при остановке: {inflight}")
    else:
        print("Ни одного кадра не пришло")
    if encode_ms:
        print(f"Кодирование кадра: медиана {statistics.median(encode_ms):.1f} мс, максимум {max(encode_ms):.1f} мс")
    if pipeline_ms:
        print(f"От кадра из PipeWire до сжатого кадра: медиана {statistics.median(pipeline_ms):.1f} мс, "
              f"максимум {max(pipeline_ms):.1f} мс")
    if args.verbose:
        print("Кодирование по кадрам, мс:", [round(x) for x in encode_ms])
        print("От PipeWire до сжатого кадра по кадрам, мс:", [round(x) for x in pipeline_ms])


if __name__ == "__main__":
    main()
