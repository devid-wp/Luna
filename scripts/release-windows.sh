#!/bin/sh
# Перехресне збирання релізу Luna для Windows x86_64 з Linux.
#
#   LLVM_MINGW=/шлях/до/llvm-mingw scripts/release-windows.sh
#       → dist/luna-windows-x86_64/ і dist/luna-windows-x86_64.zip
#
# Ціль Rust: x86_64-pc-windows-gnullvm (компонування — lld з llvm-mingw).
# Потрібно:
#   * LLVM_MINGW — розпакований реліз https://github.com/mstorsjo/llvm-mingw (ucrt);
#   * rust-std для x86_64-pc-windows-gnullvm: або через rustup
#     (`rustup target add x86_64-pc-windows-gnullvm`), або (без rustup) теку-sysroot
#     у RUST_WIN_SYSROOT із lib/rustlib/x86_64-pc-windows-gnullvm з офіційного
#     архіву rust-std тієї ж версії, що й rustc;
#   * zip.
# Linux-збірку скрипт не чіпає: окрема target-тека, змінні лише для Windows-цілі.

set -eu

ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

fail() {
    printf 'Помилка: %s\n' "$*" >&2
    exit 1
}

TARGET=x86_64-pc-windows-gnullvm
[ -n "${LLVM_MINGW:-}" ] || fail "задайте LLVM_MINGW (тека llvm-mingw)"
MINGW_BIN=$LLVM_MINGW/bin
[ -x "$MINGW_BIN/x86_64-w64-mingw32-clang" ] || fail "у $MINGW_BIN немає x86_64-w64-mingw32-clang"
command -v zip >/dev/null 2>&1 || fail "немає zip"

VERSION=$(cargo pkgid -p luna | sed 's/.*[#@]//')
NAME=luna-windows-x86_64
TARGET_DIR=$ROOT/target/dist-windows
STAGE=$ROOT/dist/$NAME
OUT=$TARGET_DIR/$TARGET/release

CARGO_HOME_DIR=${CARGO_HOME:-$HOME/.cargo}
FLAGS="--remap-path-prefix=$HOME=~ --remap-path-prefix=$CARGO_HOME_DIR=cargo --remap-path-prefix=$ROOT=luna"
if [ -n "${RUST_WIN_SYSROOT:-}" ]; then
    FLAGS="--sysroot=$RUST_WIN_SYSROOT $FLAGS"
fi
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER="$MINGW_BIN/x86_64-w64-mingw32-clang"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUSTFLAGS="$FLAGS"
export CC_x86_64_pc_windows_gnullvm="$MINGW_BIN/x86_64-w64-mingw32-clang"
export CXX_x86_64_pc_windows_gnullvm="$MINGW_BIN/x86_64-w64-mingw32-clang++"
export AR_x86_64_pc_windows_gnullvm="$MINGW_BIN/llvm-ar"
export RC_x86_64_pc_windows_gnullvm="$MINGW_BIN/x86_64-w64-mingw32-windres"
export CFLAGS_x86_64_pc_windows_gnullvm="-ffile-prefix-map=$ROOT=luna -ffile-prefix-map=$CARGO_HOME_DIR=cargo -ffile-prefix-map=$HOME=~"
export CXXFLAGS_x86_64_pc_windows_gnullvm="$CFLAGS_x86_64_pc_windows_gnullvm"

printf 'Luna %s: збирання release для %s…\n' "$VERSION" "$TARGET"
cargo build --release --locked --target "$TARGET" -p luna --bin luna --target-dir "$TARGET_DIR"
EXE=$OUT/luna.exe
[ -f "$EXE" ] || fail "немає $EXE"

# ---- DLL ----
# Системні DLL Windows (є в кожній Windows 10/11) не кладемо; решту імпортів
# шукаємо в runtime llvm-mingw і кладемо поруч з exe. Невідома DLL — помилка.
READOBJ=$MINGW_BIN/llvm-readobj
[ -x "$READOBJ" ] || READOBJ=llvm-readobj
imports() {
    "$READOBJ" --coff-imports "$1" | sed -n 's/^ *Name: \(.*\.dll\)$/\1/Ip' | sort -u
}
is_system() {
    case $(printf '%s' "$1" | tr 'A-Z' 'a-z') in
        api-ms-win-*|ext-ms-win-*|kernel32.dll|kernelbase.dll|user32.dll|gdi32.dll|advapi32.dll|\
        ole32.dll|oleaut32.dll|shell32.dll|shlwapi.dll|ws2_32.dll|bcrypt.dll|bcryptprimitives.dll|\
        ntdll.dll|userenv.dll|iphlpapi.dll|secur32.dll|crypt32.dll|ncrypt.dll|dwmapi.dll|uxtheme.dll|\
        imm32.dll|comctl32.dll|comdlg32.dll|opengl32.dll|d3d11.dll|d3d12.dll|dxgi.dll|d3dcompiler_47.dll|\
        dwrite.dll|d2d1.dll|windowscodecs.dll|mf.dll|mfplat.dll|mfreadwrite.dll|winmm.dll|avrt.dll|\
        mmdevapi.dll|propsys.dll|setupapi.dll|cfgmgr32.dll|hid.dll|dbghelp.dll|psapi.dll|version.dll|\
        winhttp.dll|wininet.dll|dnsapi.dll|netapi32.dll|wlanapi.dll|combase.dll|coremessaging.dll|\
        powrprof.dll|uiautomationcore.dll|msvcrt.dll|ucrtbase.dll|rpcrt4.dll|synchronization.dll|onecore.dll|windows.ui.dll|\
        mswsock.dll|winspool.drv|sspicli.dll|credui.dll|wtsapi32.dll|dcomp.dll|d3d9.dll|ntoskrnl.exe)
            return 0 ;;
    esac
    return 1
}

rm -rf "$STAGE" "$ROOT/dist/$NAME.zip"
mkdir -p "$STAGE"
cp "$EXE" "$STAGE/Luna.exe"
"$MINGW_BIN/llvm-strip" "$STAGE/Luna.exe" 2>/dev/null || true

RUNTIME=$LLVM_MINGW/x86_64-w64-mingw32/bin
todo="$STAGE/Luna.exe"
SYSTEM_DLLS=""
BUNDLED=""
while [ -n "$todo" ]; do
    next=""
    for f in $todo; do
        for dll in $(imports "$f"); do
            if is_system "$dll"; then
                case " $SYSTEM_DLLS " in *" $dll "*) ;; *) SYSTEM_DLLS="$SYSTEM_DLLS $dll" ;; esac
                continue
            fi
            [ -f "$STAGE/$dll" ] && continue
            [ -f "$RUNTIME/$dll" ] || fail "імпорт $dll не системний і не з runtime llvm-mingw — перевірте"
            cp "$RUNTIME/$dll" "$STAGE/$dll"
            BUNDLED="$BUNDLED $dll"
            next="$next $STAGE/$dll"
        done
    done
    todo=$next
done

install -m 644 packaging/windows/README.md "$STAGE/README.md"
install -m 644 packaging/windows/TESTING.md "$STAGE/TESTING.md"
sh scripts/check-secrets.sh "$STAGE/Luna.exe" || fail "знайдено вбудовані секрети (див. вище)"
printf '%s\n' "$VERSION" >"$STAGE/VERSION.txt"
{
    printf 'Luna %s (Windows x86_64) — залежності цієї збірки (згенеровано скриптом релізу).\n\n' "$VERSION"
    printf 'DLL у цій теці (runtime llvm-mingw):%s\n' "${BUNDLED:- немає}"
    printf '\nСистемні DLL Windows, які імпортує Luna.exe:\n'
    for d in $SYSTEM_DLLS; do printf '  %s\n' "$d"; done
} >"$STAGE/DEPENDENCIES.txt"

(cd "$ROOT/dist" && zip -qr9X "$NAME.zip" "$NAME" && sha256sum "$NAME.zip" >"$NAME.zip.sha256")

printf '\nГотово: dist/%s.zip\n  DLL поруч з exe:%s\n' "$NAME" "${BUNDLED:- немає}"
