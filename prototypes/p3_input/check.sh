#!/bin/bash
# Проверка печати с телефона в отдельном сеансе (см. session.sh): печатает строки командой
# `window-share type-test` и сравнивает с тем, что получило окно text_window.py.
#   ./session.sh start && ./check.sh && ./session.sh stop
set -uo pipefail
cd "$(dirname "$0")"
T=${WS_TEST_DIR:-${XDG_RUNTIME_DIR:-/tmp}/ws-input-test}
B=${WS_BIN:-../../desktop/target/debug/window-share}
LOG="$T/text-$$.log"

./session.sh run timeout 3000 python3 text_window.py > "$LOG" 2>&1 &
for _ in $(seq 30); do grep -aq '^READY' "$LOG" 2>/dev/null && break; sleep 0.2; done
PID=$(grep -aoE '^READY [0-9]+' "$LOG" | cut -d' ' -f2)
trap 'kill "$PID" 2>/dev/null; rm -f "$LOG"' EXIT
[ -n "$PID" ] || { echo "окно проверки не открылось"; exit 1; }
./session.sh overview-off
sleep 0.5

last() { grep -a '^TEXT:' "$LOG" | tail -1 | sed 's/^TEXT://'; }
clear_field() { kill -USR1 "$PID"; sleep 0.3; }
type_text() { ./session.sh run timeout 60 "$B" type-test "$1" > /dev/null 2>&1; }

pass=0; fail=0
check() {  # check НАЗВАНИЕ ОЖИДАНИЕ ТЕКСТ...
    local name=$1 want=$2; shift 2
    clear_field
    for part in "$@"; do type_text "$part"; done
    sleep 0.4
    local got; got=$(last)
    if [ "$got" = "$want" ]; then pass=$((pass+1)); echo "ВЕРНО   $name"; else fail=$((fail+1)); echo "ОШИБКА  $name: ждали «$want», получили «$got»"; fi
}

check "русский и английский вперемешку" 'Привет, hello! Мир 123' 'Привет, hello! Мир 123'
check "знаки только одной раскладки" 'mail@site.com №5 ёж #1' 'mail@site.com №5 ёж #1'
check "Backspace и Enter" 'ac\nd' 'ab{backspace}c{enter}d'
check "Ctrl+A при русской раскладке" 'Ю' 'где' '{ctrl+a}Ю'
check "первая клавиша нового сеанса" '12345678' 1 2 3 4 5 6 7 8
check "заглавные" 'ABC Где' 'ABC Где'
echo "итог: верно $pass, ошибок $fail"
[ "$fail" -eq 0 ]
