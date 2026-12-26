# window_share: приложение для телефона

Kotlin, Jetpack Compose. Пока здесь только каркас: главный экран с карточкой ноутбука, кнопкой «Подключиться» и настройками.

## Сборка и установка

Нужны JDK 17 и Android SDK. Путь к SDK задаётся в `local.properties` (`sdk.dir=...`) или в переменной `ANDROID_HOME`.

```bash
./gradlew assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

## Версии

Gradle 9.1, Android Gradle Plugin 9.0.1, Kotlin 2.2.10, Compose BOM 2026.06.00 (Compose 1.11). Compose 1.12 и новее требует Android Gradle Plugin 9.1 и Android API 37: обновим инструменты сборки отдельным шагом. Минимальная версия Android: 11 (API 30).
