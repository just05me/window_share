#!/usr/bin/env python3
"""Поддельный телефон для проверки ввода: принимает сеанс ноутбука на 127.0.0.1:8791
и шлёт ему ввод по протоколу window_share, как приложение на телефоне.

Сценарий - строка: обычные знаки уходят как текст (Unicode), в фигурных скобках -
клавиши и сочетания: {enter}, {backspace}, {ctrl+a}, {alt+tab}, {super}, а {wait:500} - пауза.
С --reorder первая отправка идёт вперемешку: ноутбук должен выполнить всё по порядку
номеров (неподтверждённое телефон повторяет каждые 60 мс).

    ./fake_phone_input.py --script 'Привет{alt+tab}hello'
"""
import argparse
import math
import random
import socket
import struct
import time

T_HELLO, T_HELLO_ACK, T_FEEDBACK, T_INPUT, T_INPUT_ACK, T_BYE = 0x01, 0x02, 0x20, 0x40, 0x41, 0x50
IN_KEY_DOWN, IN_KEY_UP, IN_TEXT = 5, 6, 7
KEYS = {
    "enter": 0xFF0D, "esc": 0xFF1B, "tab": 0xFF09, "backspace": 0xFF08, "delete": 0xFFFF,
    "left": 0xFF51, "up": 0xFF52, "right": 0xFF53, "down": 0xFF54,
    "home": 0xFF50, "end": 0xFF57, "pageup": 0xFF55, "pagedown": 0xFF56,
    "shift": 0xFFE1, "ctrl": 0xFFE3, "alt": 0xFFE9, "super": 0xFFEB, "space": 0x20,
}
MODIFIERS = {"shift", "ctrl", "alt", "super"}


def header(kind, session):
    return struct.pack("<BBBBI", 0x57, 1, kind, 0, session)


def parse(script):
    """Сценарий → список шагов: ("input", вид, код) или ("wait", секунды)."""
    steps, i = [], 0
    while i < len(script):
        if script[i] == "{" and "}" in script[i:]:
            j = script.index("}", i)
            name = script[i + 1:j].lower()
            i = j + 1
            if name.startswith("wait:"):
                steps.append(("wait", int(name[5:]) / 1000))
                continue
            parts = name.split("+")
            mods = [KEYS[p] for p in parts if p in MODIFIERS and p != parts[-1]]
            last = parts[-1]
            key = KEYS.get(last) or ord(last[0])
            for m in mods:
                steps.append(("input", IN_KEY_DOWN, m))
            steps.append(("input", IN_KEY_DOWN, key))
            steps.append(("input", IN_KEY_UP, key))
            for m in reversed(mods):
                steps.append(("input", IN_KEY_UP, m))
            continue
        steps.append(("input", IN_TEXT, ord(script[i])))
        i += 1
    return steps


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--script", required=True)
    ap.add_argument("--start", type=float, default=2.0, help="через сколько секунд после начала сеанса печатать")
    ap.add_argument("--after", type=float, default=2.0, help="сколько секунд ждать после сценария")
    ap.add_argument("--reorder", action="store_true")
    ap.add_argument("--port", type=int, default=8791)
    args = ap.parse_args()

    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", args.port))
    sock.settimeout(0.01)
    session = laptop = None
    while session is None:
        try:
            data, laptop = sock.recvfrom(2048)
        except socket.timeout:
            continue
        if len(data) >= 19 and data[2] == T_HELLO:
            session = struct.unpack_from("<I", data, 4)[0]
            sock.sendto(header(T_HELLO_ACK, session) + data[8:14], laptop)
    print(f"сеанс {session:08x}", flush=True)

    steps = parse(args.script)
    pending = {}  # номер → (пакет, время отправки)
    seq = 0
    start = last_fb = time.monotonic()
    queue = []
    t_next = start + args.start
    done_at = None
    while True:
        now = time.monotonic()
        if now - last_fb > 0.1:
            sock.sendto(header(T_FEEDBACK, session) + struct.pack("<7I", 0, 0, 0, 0, 0, 0, 0), laptop)
            last_fb = now
        # Следующая порция сценария: всё до паузы уходит разом.
        if steps and now >= t_next:
            batch = []
            while steps and steps[0][0] == "input":
                _, kind, code = steps.pop(0)
                seq += 1
                packet = header(T_INPUT, session) + struct.pack("<BIffI", kind, seq, math.nan, math.nan, code)
                batch.append((seq, packet))
            if args.reorder:
                random.shuffle(batch)
            for s, packet in batch:
                sock.sendto(packet, laptop)
                pending[s] = (packet, now)
            if steps and steps[0][0] == "wait":
                t_next = now + steps.pop(0)[1]
        for s in sorted(pending)[:24]:
            packet, sent = pending[s]
            if now - sent >= 0.06:
                sock.sendto(packet, laptop)
                pending[s] = (packet, now)
        if not steps and not pending and done_at is None:
            done_at = now
            print(f"всё подтверждено за {now - start - args.start:.2f} с", flush=True)
        if done_at is not None and now - done_at > args.after:
            break
        try:
            data, _ = sock.recvfrom(2048)
        except socket.timeout:
            continue
        if data[2] == T_INPUT_ACK and len(data) >= 12:
            pending.pop(struct.unpack_from("<I", data, 8)[0], None)
        elif data[2] == T_BYE:
            print("ноутбук закончил сеанс")
            return
    sock.sendto(header(T_BYE, session), laptop)


if __name__ == "__main__":
    main()
