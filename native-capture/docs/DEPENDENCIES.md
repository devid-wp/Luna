# Системные зависимости

Версии — с тестовой машины (Gentoo, ядро 6.18.60-gentoo-dist-bin). Требования ниже
отмечены: **[проверено]** — работало именно с этими версиями, **[минимум]** — взято из
кода/документации, на старых версиях не запускалось.

## 1. Linux / Wayland (то, что реализовано)

### Сборка

| Что | Версия | Зачем |
|---|---|---|
| Rust | ≥ 1.88 (edition 2024) [минимум]; 1.98.1 [проверено] | |
| `media-video/pipewire` (заголовки, `libpipewire-0.3`, `libspa-0.2`) | ≥ 0.3.50 [минимум: фича `v0_3_50`]; 1.6.9 [проверено] | клиент PipeWire |
| `pkg-config` | любой | поиск pipewire |
| `libclang` (из `llvm-core/clang`) | 22.1.8 [проверено] | `bindgen` в `pipewire-sys`; при необходимости `LIBCLANG_PATH=/usr/lib/llvm/22/lib64` |
| `dev-libs/wayland` | 1.26.0 | только для `luna-capture-testsource` |

Сам backend (`luna-capture-linux`) от `libwayland` не зависит: выбор источника — через
D-Bus портала (`zbus` внутри `ashpd`), без собственного Wayland-соединения.

### Запуск

| Что | Версия [проверено] | Примечание |
|---|---|---|
| PipeWire | 1.6.9 | `pipewire` с USE `sound-server` (+ `pulseaudio` для совместимости) |
| WirePlumber | 0.5.18 | менеджер сессии; связывает наш поток с sink |
| `sys-apps/xdg-desktop-portal` | 1.20.4-r1 | фронтенд портала |
| Портал-бэкенд с ScreenCast | `xdg-desktop-portal-gnome` 49.0 | см. §3 |
| Композитор с ScreenCast | niri 26.04 (USE `screencast dbus`) | собран с `libpipewire` |
| Ядро | `dma-buf` mmap и `DMA_BUF_IOCTL_SYNC` | стандартны |

Права: обычный пользователь; доступ к экрану выдаёт портал диалогом.

## 2. Другие сессии

| Окружение | Статус |
|---|---|
| GNOME / KDE / Sway / Hyprland + свой портал-бэкенд | **не проверялось.** Путь портала универсален по замыслу, но SHM/DMA-BUF-поведение и `SPA_META_Header` у каждого композитора свои |
| X11 | **не реализовано** (звук через PipeWire работает независимо) |
| PulseAudio без PipeWire | **не поддерживается** (звуковой путь нативный PipeWire) |
| Windows | **написано, не запускалось** — §6 и WINDOWS_PLAN.md |
| macOS | **не реализовано** (ScreenCaptureKit; минимальные версии ОС для видео и для звука уточнить при реализации) |

## 3. Настройка портала на этой машине

`/usr/share/xdg-desktop-portal/niri-portals.conf` отдаёт ScreenCast бэкенду `gnome`;
в `~/.config/xdg-desktop-portal/portals.conf` задано `ScreenCast=gnome`. `gnome.portal`
содержит `UseIn=gnome`, но при `XDG_CURRENT_DESKTOP=niri` выбор идёт по `*-portals.conf`
— работает.

## 4. Обнаруженная проблема окружения: устаревшие возможности портала

На тестовой машине фронтенд `xdg-desktop-portal` (процесс запущен раньше бэкенда
`-gnome`) отдавал **`AvailableSourceTypes = 0` и `AvailableCursorModes = 0`**, тогда как
сам бэкенд отдаёт `7`. Следствие: любой клиент, задающий режим курсора, получает
`Unavailable cursor mode 2` (так упал и `pinray`). Проверка:

```sh
busctl --user get-property org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop \
  org.freedesktop.portal.ScreenCast AvailableCursorModes     # ожидаем u 7, получили u 0
busctl --user introspect org.freedesktop.impl.portal.desktop.gnome /org/freedesktop/portal/desktop \
  org.freedesktop.impl.portal.ScreenCast | grep AvailableCursorModes   # u 7
```

Исправление — перезапуск фронтенда (он активируется по D-Bus заново), например
`pkill -x xdg-desktop-portal`, после чего портал поднимется при следующем обращении.
**Я это не делал**: процесс не мной запущен, а перезапуск затрагивает другие приложения.
Backend Luna работает и без перезапуска (лестница параметров, ARCHITECTURE §5.2), но
режим курсора в этом состоянии выбрать нельзя — используется умолчание портала.
Если после перезапуска возможности стали `7`, это стоит повторить с тестом синхронизации
и записать результат в TEST_REPORT.

## 5. Для разработчиков: команды

```sh
cd native-capture
cargo build --release --workspace
cargo test --workspace                                   # 13 тестов, без портала
cargo clippy --workspace --all-targets -- -D warnings

./target/release/luna-capture-probe --audio --seconds 10               # без диалога
./target/release/luna-capture-probe --video --audio --seconds 10       # диалог выбора
python3 -I scripts/sync_test.py /tmp/run                               # эталонный тест (выбрать МОНИТОР)
```

`ffmpeg`/`ffplay` ни в продукте, ни в тестах не нужны.

## 6. Windows

| Что | Значение | Статус |
|---|---|---|
| ОС | Windows 10 1903+ для WGC (по документации Microsoft; в коде `IsSupported()` проверяется для пикера) | не проверено запуском |
| Курсор в кадре | `IsCursorCaptureEnabled`: Windows 10 2004+; на старых — игнорируется | не проверено |
| Rust target | `x86_64-pc-windows-msvc` (rustc 1.98.1: type-check и clippy пройдены кросс-проверкой) | линковка не проверялась |
| Сборка | Visual Studio Build Tools (C++), Windows 10/11 SDK — линкер и import-библиотеки | на этой машине нет |
| Крейт `windows` | 0.101.0 (фичи: Graphics_Capture, Direct3D11, WinRT interop, Media_Audio, Com, Threading, Shell…) | type-check пройден |
| Рантайм | только системные DLL (ожидаемо: `d3d11`, `dxgi`, `combase`, `ole32`, `mmdevapi`; список по импортам не снимался) | не проверено |
| Внешние процессы, FFmpeg, XWayland-аналоги | не используются | — |

Лицензии зависимостей Windows-сборки (124 пакета, `cargo metadata`): MIT / Apache-2.0 и их
сочетания, плюс по одному BSD-3-Clause, ISC, Unicode-3.0 (в сочетании с MIT/Apache),
Apache-2.0 WITH LLVM-exception. Копилефтных нет. Крейт `windows` и его подкрейты — `MIT OR
Apache-2.0`.

### Один исполняемый файл Luna

Backend — статическая Rust-библиотека без DLL-зависимостей кроме системных, поэтому
включается в единый `.exe` обычной статической линковкой. Не проверялось: фактическая сборка
всего Luna с этим крейтом, размер, поведение с `crt-static`.

### Кросс-проверка с Linux (как делалось здесь)

На Linux-хосте без SDK линковка невозможна, но type-check и clippy работают, если добавить
стандартную библиотеку таргета (официальный `rust-std-1.98.1-x86_64-pc-windows-msvc.tar.xz`) в
копию sysroot и передать `RUSTFLAGS=--sysroot=…`:

```sh
cargo clippy -p luna-capture-api -p luna-capture-windows -p luna-capture-wintest \
  -p luna-capture-probe --all-targets --target x86_64-pc-windows-msvc -- -D warnings
```
Это проверяет типы и сигнатуры API `windows`, но **не** доказывает ни линковку, ни работу.
