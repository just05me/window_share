#!/bin/bash
# Отдельный невидимый сеанс GNOME Shell для проверки ввода: свой D-Bus, свои настройки
# (раскладки us и ru), свой Wayland. Если в нём что-то упадёт, рабочий сеанс не пострадает.
#
#   ./session.sh start         запустить
#   ./session.sh run КОМАНДА   выполнить команду внутри (окна и вызовы D-Bus попадут туда)
#   ./session.sh stop          остановить
#
# Окно для проверки печати: ./session.sh run python3 text_window.py (печатает содержимое поля).
# В сеансе выключены автоподключение дисков и блокировка экрана, чтобы он не трогал
# подключённые устройства и не принимал набранный текст за пароль.
set -euo pipefail
T=${WS_TEST_DIR:-${XDG_RUNTIME_DIR:-/tmp}/ws-input-test}
DISPLAY_NAME=wayland-wstest

inside() {
    env -u DISPLAY -u WAYLAND_SOCKET \
        DBUS_SESSION_BUS_ADDRESS="$(cat "$T/bus")" WAYLAND_DISPLAY="$DISPLAY_NAME" GDK_BACKEND=wayland \
        XDG_CONFIG_HOME="$T/config" XDG_DATA_HOME="$T/data" XDG_CACHE_HOME="$T/cache" XDG_STATE_HOME="$T/state" \
        GSETTINGS_BACKEND=keyfile "$@"
}

case "${1:-start}" in
start)
    mkdir -p "$T"/config/glib-2.0/settings "$T"/data "$T"/cache "$T"/state
    cat > "$T/config/glib-2.0/settings/keyfile" <<'KEYFILE'
[org/gnome/desktop/input-sources]
sources=[('xkb', 'us'), ('xkb', 'ru')]
mru-sources=[('xkb', 'us'), ('xkb', 'ru')]

[org/gnome/desktop/media-handling]
automount=false
automount-open=false

[org/gnome/desktop/screensaver]
lock-enabled=false

[org/gnome/desktop/session]
idle-delay=uint32 0

[org/gnome/desktop/notifications]
show-banners=false
KEYFILE
    rm -f "$T/bus" "$T/shell.pid"
    env -i HOME="$HOME" USER="$USER" LANG="${LANG:-C.UTF-8}" PATH=/usr/bin:/bin \
        XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" XDG_CONFIG_HOME="$T/config" XDG_DATA_HOME="$T/data" \
        XDG_CACHE_HOME="$T/cache" XDG_STATE_HOME="$T/state" GSETTINGS_BACKEND=keyfile \
        GIO_USE_VFS=local GIO_USE_VOLUME_MONITOR=unix GVFS_DISABLE_FUSE=1 \
        dbus-run-session -- sh -c 'echo "$DBUS_SESSION_BUS_ADDRESS" > "$0/bus"; echo $$ > "$0/shell.pid"; exec gnome-shell --headless --wayland --no-x11 --virtual-monitor 1280x720 --wayland-display '"$DISPLAY_NAME" "$T" \
        > "$T/shell.log" 2>&1 &
    for _ in $(seq 50); do
        [ -S "$XDG_RUNTIME_DIR/$DISPLAY_NAME" ] && [ -s "$T/bus" ] && break
        sleep 0.2
    done
    if [ ! -S "$XDG_RUNTIME_DIR/$DISPLAY_NAME" ]; then echo "не запустился, см. $T/shell.log"; exit 1; fi
    # GNOME открывается в обзоре: закрываем его, иначе напечатанное уйдёт в поиск.
    "$0" overview-off
    echo "сеанс запущен: $T"
    ;;
overview-off)
    for _ in $(seq 25); do
        inside gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell \
            --method org.freedesktop.DBus.Properties.Set org.gnome.Shell OverviewActive "<false>" > /dev/null 2>&1 \
            && [ "$(inside gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell \
                --method org.freedesktop.DBus.Properties.Get org.gnome.Shell OverviewActive 2>/dev/null)" = "(<false>,)" ] \
            && break
        sleep 0.2
    done
    ;;
run)
    shift
    inside "$@"
    ;;
stop)
    if [ -s "$T/shell.pid" ]; then kill "$(cat "$T/shell.pid")" 2>/dev/null || true; fi
    rm -f "$T/shell.pid"
    echo "сеанс остановлен"
    ;;
esac
