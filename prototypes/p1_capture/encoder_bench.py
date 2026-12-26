#!/usr/bin/env python3
"""П1, часть 1: скорость кодирования H.264 для картинки 1920x1080 при 60 кадрах/с.

Скрипт заранее рисует несколько кадров тестовой картинки, которая каждый кадр
целиком сдвигается (тяжёлый случай, как при прокрутке), и подаёт их по кругу
ровно 60 раз в секунду. Так замер не упирается в рисование картинки.
Меряется:
- перевод цвета BGRx -> NV12/I420 (videoconvert), как будет при захвате экрана;
- время кодирования кадра: от входа в кодировщик до выхода сжатого кадра;
- сколько кадров в секунду реально выходит, битрейт и нагрузка на процессор.

Кадры на входе и выходе сопоставляются по порядку: B-кадров нет, порядок не
меняется. Метки времени для этого не годятся: кодировщики сдвигают их на 1000 часов.

Запуск: python3 encoder_bench.py [--seconds 10] [--only va-fast,x264]
"""

import argparse
import collections
import resource
import statistics
import threading
import time

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, Gst  # noqa: E402

WIDTH, HEIGHT, FPS = 1920, 1080, 60
BITRATE_KBPS = 12000
LOOP_FRAMES = 20
WARMUP_FRAMES = 30

CPU_NV12 = ("videoconvert n-threads=4", "video/x-raw,format=NV12")
CPU_I420 = ("videoconvert n-threads=4", "video/x-raw,format=I420")
GPU_NV12 = ("vapostproc", "video/x-raw(memory:VAMemory),format=NV12")
LP_CQP = "vah264lpenc rate-control=cqp qpi=24 qpp=26 key-int-max=600 b-frames=0 ref-frames=1 target-usage=7"
VME = f"vah264enc bitrate={BITRATE_KBPS} key-int-max=600 b-frames=0 ref-frames=1 target-usage=7"

# Вариант: (перевод цвета, формат после него, кодировщик).
# vah264lpenc умеет только cqp (постоянное качество, без битрейта).
# vapostproc и vah264enc есть только с несвободным драйвером intel-media-va-driver-non-free.
CONFIGS = {
    "cpu+lp-cqp": (*CPU_NV12, LP_CQP),
    "gpu+lp-cqp": (*GPU_NV12, LP_CQP),
    "gpu+cbr": (*GPU_NV12, f"{VME} rate-control=cbr cpb-size={BITRATE_KBPS // 6}"),
    "gpu+vcm": (*GPU_NV12, f"{VME} rate-control=vcm"),
    "x264": (*CPU_I420, f"x264enc tune=zerolatency speed-preset=ultrafast bitrate={BITRATE_KBPS} "
             "key-int-max=600 bframes=0"),
    "openh264": (*CPU_I420, f"openh264enc usage-type=screen rate-control=bitrate "
                 f"bitrate={BITRATE_KBPS * 1000} complexity=low gop-size=600"),
}
DEFAULT = ["cpu+lp-cqp", "gpu+lp-cqp", "gpu+cbr", "gpu+vcm", "x264"]


def pct(values, p):
    values = sorted(values)
    return values[min(len(values) - 1, int(len(values) * p))]


def prerender():
    """Рисует LOOP_FRAMES кадров BGRx заранее."""
    pipeline = Gst.parse_launch(
        f"videotestsrc num-buffers={LOOP_FRAMES} pattern=smpte horizontal-speed=8 ! "
        f"video/x-raw,format=BGRx,width={WIDTH},height={HEIGHT},framerate={FPS}/1 ! "
        "appsink name=sink sync=false"
    )
    sink = pipeline.get_by_name("sink")
    pipeline.set_state(Gst.State.PLAYING)
    frames, caps = [], None
    while True:
        sample = sink.emit("pull-sample")
        if sample is None:
            break
        caps = sample.get_caps()
        frames.append(sample.get_buffer().copy_deep())
    pipeline.set_state(Gst.State.NULL)
    return frames, caps


def run(name, config, seconds, frames, caps):
    converter, conv_caps, encoder = config
    desc = (
        f"appsrc name=src is-live=true format=time do-timestamp=true ! "
        f"{converter} name=conv ! {conv_caps} ! "
        f"{encoder} name=enc ! h264parse ! fakesink sync=false"
    )
    try:
        pipeline = Gst.parse_launch(desc)
    except GLib.Error as err:
        return {"name": name, "error": err.message}
    src = pipeline.get_by_name("src")
    src.set_property("caps", caps)

    conv_in, enc_in = collections.deque(), collections.deque()
    convert_ms, encode_ms = [], []
    st = {"frames": 0, "bytes": 0, "error": None, "t0": None, "ru0": None}

    def on_conv_in(_pad, _info):
        conv_in.append(time.perf_counter_ns())
        return Gst.PadProbeReturn.OK

    def on_enc_in(_pad, _info):
        now = time.perf_counter_ns()
        enc_in.append(now)
        if conv_in:
            convert_ms.append((now - conv_in.popleft()) / 1e6)
        return Gst.PadProbeReturn.OK

    def on_enc_out(_pad, info):
        now = time.perf_counter_ns()
        st["frames"] += 1
        if enc_in:
            encode_ms.append((now - enc_in.popleft()) / 1e6)
        st["bytes"] += info.get_buffer().get_size()
        if st["frames"] == WARMUP_FRAMES:
            st["t0"], st["ru0"] = now, resource.getrusage(resource.RUSAGE_SELF)
            convert_ms.clear()
            encode_ms.clear()
            st["bytes"] = 0
        return Gst.PadProbeReturn.OK

    pipeline.get_by_name("conv").get_static_pad("sink").add_probe(Gst.PadProbeType.BUFFER, on_conv_in)
    enc = pipeline.get_by_name("enc")
    enc.get_static_pad("sink").add_probe(Gst.PadProbeType.BUFFER, on_enc_in)
    enc.get_static_pad("src").add_probe(Gst.PadProbeType.BUFFER, on_enc_out)

    loop = GLib.MainLoop()

    def on_message(_bus, msg):
        if msg.type == Gst.MessageType.ERROR:
            err, _dbg = msg.parse_error()
            st["error"] = err.message
            loop.quit()

    bus = pipeline.get_bus()
    bus.add_signal_watch()
    bus.connect("message", on_message)
    pipeline.set_state(Gst.State.PLAYING)

    stop = threading.Event()

    def feeder():
        period, i = 1 / FPS, 0
        next_t = time.perf_counter()
        while not stop.is_set():
            src.emit("push-buffer", frames[i % len(frames)].copy())
            i += 1
            next_t += period
            delay = next_t - time.perf_counter()
            if delay > 0:
                time.sleep(delay)

    thread = threading.Thread(target=feeder, daemon=True)
    thread.start()
    GLib.timeout_add(int(seconds * 1000), loop.quit)
    loop.run()
    t1, ru1 = time.perf_counter_ns(), resource.getrusage(resource.RUSAGE_SELF)
    stop.set()
    thread.join()
    pipeline.set_state(Gst.State.NULL)
    bus.remove_signal_watch()

    if st["error"] or not st["t0"] or not encode_ms:
        return {"name": name, "error": st["error"] or f"на выходе всего {st['frames']} кадров"}
    wall = (t1 - st["t0"]) / 1e9
    cpu = (ru1.ru_utime - st["ru0"].ru_utime) + (ru1.ru_stime - st["ru0"].ru_stime)
    return {
        "name": name,
        "fps": len(encode_ms) / wall,
        "conv_mean": statistics.mean(convert_ms),
        "conv_p95": pct(convert_ms, 0.95),
        "enc_mean": statistics.mean(encode_ms),
        "enc_p95": pct(encode_ms, 0.95),
        "enc_max": max(encode_ms),
        "mbps": st["bytes"] * 8 / wall / 1e6,
        "cpu": cpu / wall * 100,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seconds", type=float, default=10)
    parser.add_argument("--only", help="через запятую: " + ",".join(CONFIGS))
    args = parser.parse_args()
    Gst.init(None)
    names = args.only.split(",") if args.only else DEFAULT
    frames, caps = prerender()
    print(f"Картинка {WIDTH}x{HEIGHT} @ {FPS}, битрейт x264 и openh264 {BITRATE_KBPS / 1000:.0f} Мбит/с, "
          f"{args.seconds:.0f} с на вариант")
    print(f"{'вариант':<12} {'кадр/с':>7} {'цвет, мс':>13} {'кодир., мс':>20} {'Мбит/с':>7} {'ЦП, %':>6}")
    print(f"{'':<12} {'':>7} {'сред':>6} {'p95':>6} {'сред':>6} {'p95':>6} {'макс':>6}")
    for name in names:
        r = run(name, CONFIGS[name], args.seconds, frames, caps)
        if "error" in r:
            print(f"{name:<12} ошибка: {r['error']}")
            continue
        print(
            f"{name:<12} {r['fps']:>7.1f} {r['conv_mean']:>6.1f} {r['conv_p95']:>6.1f} "
            f"{r['enc_mean']:>6.1f} {r['enc_p95']:>6.1f} {r['enc_max']:>6.1f} {r['mbps']:>7.1f} {r['cpu']:>6.0f}"
        )


if __name__ == "__main__":
    main()
