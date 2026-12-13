# Luna — нативне захоплення екрана й системного звуку (прототип)

Окремий workspace; основні крейти Luna підключають його як path-залежності (`luna-capture-api`, `luna-capture-linux`, `luna-capture-windows`).

**Що є:** нативний backend для **Linux/Wayland** (XDG Desktop Portal + PipeWire),
спільний контракт для всіх платформ, пробник і тест синхронізації за еталонними часами.
**Windows:** backend написано, він збирається (type-check + clippy під `x86_64-pc-windows-msvc`), але **жодного разу не запускався на справжній Windows**.
**Чого немає:** macOS, X11. Кодування й передача учням — окремий крейт `luna-media` в основному workspace.

| Платформа | Відео | Системний звук | Статус |
|---|---|---|---|
| Linux Wayland, niri 26.04 + PipeWire 1.6.9 | монітор ✔, вікно ✔ | ✔ (монітор sink) | **перевірено на одній машині** |
| Linux Wayland, інші композитори | — | ✔ | не перевірялось |
| Linux X11 | — | ✔ (PipeWire) | відео не реалізовано |
| Windows (WGC + D3D11 + WASAPI) | написано | написано | **не запускалось на Windows**: [WINDOWS_PLAN.md](docs/WINDOWS_PLAN.md) |
| macOS (ScreenCaptureKit) | — | — | зарезервовано в контракті |

Головні виміряні результати (докладно — [TEST_REPORT.md](docs/TEST_REPORT.md)):
похибка `pts` звуку відносно істинного моменту випромінювання **+0,1 мс (σ 0,6)**,
відео **−12…−13 мс** (стала), монотонність і дрейф — без порушень.

## Документи

Це технічна документація для розробників; вона ще російською (див. примітку в корені проєкту).

* [ARCHITECTURE.md](docs/ARCHITECTURE.md) — шари, контракт, модель часу, рішення.
* [LIBRARIES.md](docs/LIBRARIES.md) — порівняння бібліотек, розбір `pinray`.
* [DEPENDENCIES.md](docs/DEPENDENCIES.md) — системні залежності, проблема з порталом.
* [TEST_REPORT.md](docs/TEST_REPORT.md) — що й як перевірено, що ні.
* [WINDOWS_PLAN.md](docs/WINDOWS_PLAN.md) — що треба довести на Windows.

## Запуск

```sh
cargo build --release --workspace
cargo test  --workspace

./target/release/luna-capture-probe --audio --seconds 10            # без діалогу
./target/release/luna-capture-probe --video --audio --seconds 10    # діалог порталу
./target/release/luna-capture-probe --video --windows-only          # лише вікна
python3 -I scripts/sync_test.py /tmp/run                            # еталонний тест (МОНІТОР)
```

`RUST_LOG=luna_capture_linux=debug` вмикає діагностику; `LUNA_DMABUF_COPY=bench`
порівнює способи копіювання dmabuf.
