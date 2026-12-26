#!/usr/bin/env python3
"""П2б: «поддельный телефон» для проверки протокола на самом ноутбуке.

Делает то же, что приложение на телефоне, кроме декодирования: отвечает на
HELLO, собирает кадры из пакетов (с восстановлением по чётности), раз в 100 мс
шлёт статистику, раз в секунду шлёт замер (probe) и ловит кадр со сменой цвета
по резкому росту размера. Один раз двигает указатель в центр экрана (ввод).

Запуск: python3 fake_phone.py [--seconds 20] [--loss 0.0]
затем на ноутбуке: window-share p2b-serve 127.0.0.1
--loss: доля пакетов, которые скрипт «теряет» нарочно (проверка чётности).
"""

import argparse
import random
import socket
import statistics
import struct
import time

MAGIC, VERSION, HEADER, MAX_PACKET = 0x57, 1, 8, 1200
PAYLOAD = MAX_PACKET - HEADER - 18
T_HELLO, T_HELLO_ACK, T_VIDEO, T_PARITY = 0x01, 0x02, 0x10, 0x11
T_FEEDBACK, T_KEYFRAME, T_PROBE, T_PONG, T_INPUT, T_INPUT_ACK, T_BYE = 0x20, 0x21, 0x30, 0x31, 0x40, 0x41, 0x50


def header(kind, session, flags=0):
    return struct.pack("<BBBBI", MAGIC, VERSION, kind, flags, session)


class Frame:
    def __init__(self, data_count, parity_count, length):
        self.data = [None] * data_count
        self.parity = [None] * parity_count
        self.length = length
        self.done = False

    def size(self, i):
        return self.length - i * PAYLOAD if i == len(self.data) - 1 else PAYLOAD

    def try_complete(self):
        """Возвращает (кадр, восстановлено пакетов) или None."""
        recovered = 0
        p = len(self.parity)
        for j in range(p):
            column = range(j, len(self.data), p)
            missing = [i for i in column if self.data[i] is None]
            if len(missing) == 1 and self.parity[j] is not None:
                rec = bytearray(self.parity[j])
                for i in column:
                    if i != missing[0]:
                        for k, b in enumerate(self.data[i]):
                            rec[k] ^= b
                self.data[missing[0]] = bytes(rec[: self.size(missing[0])])
                recovered += 1
        if any(d is None for d in self.data):
            return None
        return b"".join(self.data), recovered


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--seconds", type=float, default=20)
    ap.add_argument("--loss", type=float, default=0.0)
    ap.add_argument("--port", type=int, default=8791)
    args = ap.parse_args()
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", args.port))
    sock.settimeout(0.01)
    print(f"Жду ноутбук на 127.0.0.1:{args.port}")
    session = laptop = None
    while session is None:
        try:
            data, laptop = sock.recvfrom(2048)
        except socket.timeout:
            continue
        if len(data) >= 19 and data[2] == T_HELLO:
            session = struct.unpack_from("<I", data, 4)[0]
            token = data[8:14]
            w, h, codec = struct.unpack_from("<HHB", data, 14)
            sock.sendto(header(T_HELLO_ACK, session) + token, laptop)
            print(f"Сеанс {session:08x}: {w}x{h}, кодек {'H.265' if codec == 2 else 'H.264'}")
    frames, sizes = {}, []
    got_frames = packets = lost_on_purpose = recovered_total = dropped = 0
    probe_id, probe_sent, probe_results, pongs = 0, None, [], []
    start = last_fb = last_probe = time.monotonic()
    moved = False
    while time.monotonic() - start < args.seconds:
        now = time.monotonic()
        if now - last_fb > 0.1:
            body = struct.pack("<7I", got_frames, packets, lost_on_purpose, recovered_total, dropped, 0, 0)
            sock.sendto(header(T_FEEDBACK, session) + body, laptop)
            last_fb = now
        if not moved and now - start > 3:
            body = struct.pack("<BIffI", 1, 1, 0.5, 0.5, 0)
            sock.sendto(header(T_INPUT, session) + body, laptop)
            moved = True
        if probe_sent is None and now - start > 4 and now - last_probe > 1.0 and len(sizes) >= 10:
            probe_id += 1
            probe_sent = time.monotonic()
            sock.sendto(header(T_PROBE, session) + struct.pack("<I", probe_id), laptop)
            last_probe = now
        try:
            data, _ = sock.recvfrom(2048)
        except socket.timeout:
            continue
        kind = data[2]
        if kind == T_PONG:
            pongs.append((time.monotonic() - probe_sent) * 1000 if probe_sent else 0)
            continue
        if kind == T_BYE:
            print("Ноутбук закончил сеанс")
            break
        if kind not in (T_VIDEO, T_PARITY):
            continue
        packets += 1
        if args.loss and random.random() < args.loss:
            lost_on_purpose += 1
            continue
        frame_id, index, dcount, pcount, length, _ts = struct.unpack_from("<IHHHII", data, HEADER)
        payload = data[HEADER + 18:]
        f = frames.setdefault(frame_id, Frame(dcount, pcount, length))
        if f.done:
            continue
        if kind == T_VIDEO:
            f.data[index] = payload
        else:
            f.parity[index - dcount] = payload
        result = f.try_complete()
        if result is None:
            continue
        frame, recovered = result
        f.done = True
        got_frames += 1
        recovered_total += recovered
        median = statistics.median(sizes[-30:]) if sizes else len(frame)
        if probe_sent is not None and len(sizes) >= 10 and len(frame) > median * 3 + 300:
            probe_results.append((time.monotonic() - probe_sent) * 1000)
            probe_sent = None
        sizes.append(len(frame))
        for old in [k for k in frames if k < frame_id - 30]:
            if not frames[old].done:
                dropped += 1
            del frames[old]
    sock.sendto(header(T_BYE, session), laptop)
    secs = time.monotonic() - start
    print(f"Кадров собрано: {got_frames} ({got_frames / secs:.1f} кадр/с), пакетов {packets}, "
          f"потеряно нарочно {lost_on_purpose}, восстановлено по чётности {recovered_total}, не собрано кадров {dropped}")
    print("Самые большие кадры, байт:", sorted(sizes)[-6:], "медиана", statistics.median(sizes) if sizes else 0)
    if pongs:
        print(f"Ответ ноутбука на замер (туда и обратно): медиана {statistics.median(pongs):.1f} мс")
    if probe_results:
        r = sorted(probe_results)
        print(f"Замер → кадр со сменой цвета собран: n={len(r)}, медиана {statistics.median(r):.0f} мс, "
              f"мин {r[0]:.0f}, макс {r[-1]:.0f}")


if __name__ == "__main__":
    main()
