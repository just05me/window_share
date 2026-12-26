#!/bin/bash
# Сборка и установка Window Share для текущего пользователя:
# собирает быструю версию и добавляет значок в меню приложений.
# Удаление: rm ~/.local/share/applications/window-share.desktop
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release
mkdir -p "$HOME/.local/share/applications"
cat > "$HOME/.local/share/applications/window-share.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Window Share
Comment=Экран ноутбука на телефоне
Exec=$PWD/target/release/window-share
Icon=video-display
Categories=Network;RemoteAccess;
StartupNotify=true
EOF
update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
echo "Готово: Window Share есть в меню приложений"
