#!/bin/bash
# Сборка и установка Window Share для текущего пользователя:
# собирает быструю версию, кладёт значок и добавляет приложение в меню.
# Удаление:
#   rm ~/.local/share/applications/io.github.just05me.WindowShare.desktop
#   rm ~/.local/share/icons/hicolor/scalable/apps/io.github.just05me.WindowShare.svg
set -euo pipefail
cd "$(dirname "$0")"
APP_ID=io.github.just05me.WindowShare
cargo build --release
mkdir -p "$HOME/.local/share/applications" "$HOME/.local/share/icons/hicolor/scalable/apps"
install -m 644 "data/$APP_ID.svg" "$HOME/.local/share/icons/hicolor/scalable/apps/$APP_ID.svg"
# Файл назван по идентификатору приложения: так GNOME связывает окно со значком в панели задач.
cat > "$HOME/.local/share/applications/$APP_ID.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Window Share
Comment=Экран ноутбука на телефоне
Exec=$PWD/target/release/window-share
Icon=$APP_ID
Categories=Network;RemoteAccess;
StartupNotify=true
StartupWMClass=$APP_ID
DESKTOP
rm -f "$HOME/.local/share/applications/window-share.desktop"
update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
gtk-update-icon-cache -q -t "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
echo "Готово: Window Share есть в меню приложений"
