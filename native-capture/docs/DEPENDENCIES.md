# Системні залежності

Версії — з тестової машини (Gentoo, ядро 6.18.60-gentoo-dist-bin). Вимоги нижче
позначено: **[перевірено]** — працювало саме з цими версіями, **[мінімум]** — узято з
коду/документації, на старих версіях не запускалося.

## 1. Linux / Wayland (те, що реалізовано)

### Збирання

| Що | Версія | Навіщо |
|---|---|---|
| Rust | ≥ 1.88 (edition 2024) [мінімум]; 1.98.1 [перевірено] | |
| `media-video/pipewire` (заголовки, `libpipewire-0.3`, `libspa-0.2`) | ≥ 0.3.50 [мінімум: фіча `v0_3_50`]; 1.6.9 [перевірено] | клієнт PipeWire |
| `pkg-config` | будь-який | пошук pipewire |
| `libclang` (з `llvm-core/clang`) | 22.1.8 [перевірено] | `bindgen` у `pipewire-sys`; за потреби `LIBCLANG_PATH=/usr/lib/llvm/22/lib64` |
| `dev-libs/wayland` | 1.26.0 | лише для `luna-capture-testsource` |

Сам backend (`luna-capture-linux`) від `libwayland` не залежить: вибір джерела — через
D-Bus порталу (`zbus` усередині `ashpd`), без власного Wayland-з'єднання.

### Запуск

| Що | Версія [перевірено] | Примітка |
|---|---|---|
| PipeWire | 1.6.9 | `pipewire` з USE `sound-server` (+ `pulseaudio` для сумісності) |
| WirePlumber | 0.5.18 | менеджер сесії; з'єднує наш потік із sink |
| `sys-apps/xdg-desktop-portal` | 1.20.4-r1 | фронтенд порталу |
| Backend порталу з ScreenCast | `xdg-desktop-portal-gnome` 49.0 | див. §3 |
| Композитор із ScreenCast | niri 26.04 (USE `screencast dbus`) | зібраний з `libpipewire` |
| Ядро | `dma-buf` mmap і `DMA_BUF_IOCTL_SYNC` | стандартні |

Права: звичайний користувач; доступ до екрана видає портал через діалог.

## 2. Інші сесії

| Оточення | Статус |
|---|---|
| GNOME / KDE / Sway / Hyprland + власний backend порталу | **не перевірялося.** Шлях через портал задумано універсальним, але поведінка SHM/DMA-BUF і `SPA_META_Header` у кожного композитора своя |
| X11 | **не реалізовано** (звук через PipeWire працює незалежно) |
| PulseAudio без PipeWire | **не підтримується** (звуковий шлях — нативний PipeWire) |
| Windows | **написано, не запускалося** — §6 і WINDOWS_PLAN.md |
| macOS | **не реалізовано** (ScreenCaptureKit; мінімальні версії ОС для відео й для звуку уточнити під час реалізації) |

## 3. Налаштування порталу на цій машині

`/usr/share/xdg-desktop-portal/niri-portals.conf` віддає ScreenCast backend'у `gnome`;
у `~/.config/xdg-desktop-portal/portals.conf` задано `ScreenCast=gnome`. `gnome.portal`
містить `UseIn=gnome`, але за `XDG_CURRENT_DESKTOP=niri` вибір іде за `*-portals.conf`
— працює.

## 4. Виявлена проблема оточення: застарілі можливості порталу

На тестовій машині фронтенд `xdg-desktop-portal` (процес запущено раніше за backend
`-gnome`) віддавав **`AvailableSourceTypes = 0` і `AvailableCursorModes = 0`**, тоді як
сам backend віддає `7`. Наслідок: будь-який клієнт, що задає режим курсора, отримує
`Unavailable cursor mode 2` (так упав і `pinray`). Перевірка:

```sh
busctl --user get-property org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop \
  org.freedesktop.portal.ScreenCast AvailableCursorModes     # очікуємо u 7, отримали u 0
busctl --user introspect org.freedesktop.impl.portal.desktop.gnome /org/freedesktop/portal/desktop \
  org.freedesktop.impl.portal.ScreenCast | grep AvailableCursorModes   # u 7
```

Виправлення — перезапуск фронтенду (він активується через D-Bus заново), наприклад
`pkill -x xdg-desktop-portal`, після чого портал підніметься під час наступного звернення.
**Я цього не робив**: процес запущено не мною, а перезапуск зачіпає інші застосунки.
Backend Luna працює й без перезапуску (драбина параметрів, ARCHITECTURE §5.2), але
режим курсора в цьому стані обрати неможливо — використовується типовий режим порталу.
Якщо після перезапуску можливості стали `7`, варто повторити тест синхронізації
й записати результат у TEST_REPORT.

## 5. Для розробників: команди

```sh
cd native-capture
cargo build --release --workspace
cargo test --workspace                                   # без порталу
cargo clippy --workspace --all-targets -- -D warnings

./target/release/luna-capture-probe --audio --seconds 10               # без діалогу
./target/release/luna-capture-probe --video --audio --seconds 10       # діалог вибору
python3 -I scripts/sync_test.py /tmp/run                               # еталонний тест (обрати МОНІТОР)
```

`ffmpeg`/`ffplay` не потрібні ні в продукті, ні в тестах.

## 6. Windows

| Що | Значення | Статус |
|---|---|---|
| ОС | Windows 10 1903+ для WGC (за документацією Microsoft; у коді `IsSupported()` перевіряється для вибору джерела) | не перевірено запуском |
| Курсор у кадрі | `IsCursorCaptureEnabled`: Windows 10 2004+; на старіших — ігнорується | не перевірено |
| Ціль Rust | `x86_64-pc-windows-msvc` (rustc 1.98.1: type-check і clippy пройдено перехресною перевіркою) | компонування не перевірялося |
| Збирання | Visual Studio Build Tools (C++), Windows 10/11 SDK — компонувальник та import-бібліотеки | на цій машині немає |
| Крейт `windows` | 0.101.0 (фічі: Graphics_Capture, Direct3D11, WinRT interop, Media_Audio, Com, Threading, Shell…) | type-check пройдено |
| Під час роботи | лише системні DLL (очікувано: `d3d11`, `dxgi`, `combase`, `ole32`, `mmdevapi`; список за імпортами не знімався) | не перевірено |
| Зовнішні процеси, FFmpeg, аналоги XWayland | не використовуються | — |

Ліцензії залежностей Windows-збірки (124 пакети, `cargo metadata`): MIT / Apache-2.0 та їх
поєднання, плюс по одному BSD-3-Clause, ISC, Unicode-3.0 (у поєднанні з MIT/Apache),
Apache-2.0 WITH LLVM-exception. Копілефтних немає. Крейт `windows` і його підкрейти — `MIT OR
Apache-2.0`.

### Один виконуваний файл Luna

Backend — статична Rust-бібліотека без DLL-залежностей, окрім системних, тому
включається в єдиний `.exe` звичайним статичним компонуванням. Не перевірялося: фактичне збирання
всієї Luna з цим крейтом, розмір, поведінка з `crt-static`.

### Перехресна перевірка з Linux (як це робилося тут)

На Linux-хості без SDK компонування неможливе, але type-check і clippy працюють, якщо додати
стандартну бібліотеку цілі (офіційний `rust-std-1.98.1-x86_64-pc-windows-msvc.tar.xz`) у
копію sysroot і передати `RUSTFLAGS=--sysroot=…`:

```sh
cargo clippy -p luna-capture-api -p luna-capture-windows -p luna-capture-wintest \
  -p luna-capture-probe --all-targets --target x86_64-pc-windows-msvc -- -D warnings
```
Це перевіряє типи й сигнатури API `windows`, але **не** доводить ні компонування, ні роботи.
