# window_share: приложение на ноутбуке

Rust, GStreamer, zbus. Пока здесь только прототипы:
- `capture-test` - проверка захвата экрана (П1): Mutter → PipeWire → кадр в видеопамяти (DMA-BUF) → `vapostproc` → `vah264enc`;
- `p2-serve` - видео на телефон по WebRTC (П2), см. [prototypes/p2_webrtc/README.md](../prototypes/p2_webrtc/README.md).

Переменные окружения `capture-test` для замеров: `WS_CURSOR=embedded` (курсор в картинке), `WS_ENCODER` (другой кодировщик), `WS_TAIL` (другой конец конвейера), `WS_FLIP=1` или `WS_FLIP=early` (окно замера меняет цвет, печатается время до сжатого кадра; нужен `WS_ENCODER` с `rate-control=vbr`).

## Сборка и запуск

Нужны пакеты из раздела «Сборка» в [docs/PLAN.md](../docs/PLAN.md), для видеокарт Intel обязательно `intel-media-va-driver-non-free`.

```bash
cargo build --release
./target/release/window-share capture-test 5
```

Mutter присылает кадр, только когда экран меняется. Чтобы во время замера кадры шли непрерывно, можно открыть окно с анимацией:

```bash
python3 ../prototypes/p1_capture/anim_window.py --seconds 8 &
```

## Замер на 2026-12-26

Intel UHD 620, около 44 кадров/с на экране с анимацией:

| | Сжатие кадра, медиана / p95 | ЦП, % одного ядра |
|---|---|---|
| без исправления (`WS_KEEP_ENCODER_DELAY=1`) | 50,2 / 52,3 мс | 13 |
| с исправлением | 3,2 / 4,2 мс | 11 |

Исправление описано в `src/capture.rs` (`mark_upstream_live`) и в [prototypes/p1_capture/README.md](../prototypes/p1_capture/README.md).
