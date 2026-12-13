//! Чтение dmabuf с CPU: синхронизация, отображение и способы копирования.
//!
//! На iGPU (проверено на AMD Ryzen 5 7430U) память линейного dmabuf читается
//! с CPU медленно (~200 МБ/с обычным memcpy). Здесь собраны варианты, чтобы
//! измерить, можно ли обойтись без GPU-импорта. См. docs/FINDINGS.md.

use std::time::Instant;

use pipewire::spa::buffer::{Data, DataType};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyMode {
    Memcpy,
    /// SSE4.1 `MOVNTDQA`: потоковые загрузки (помогают на write-combined памяти).
    Stream,
    /// 4 потока, каждый — memcpy своей четверти кадра.
    ParMemcpy,
    /// 4 потока, каждый — потоковые загрузки.
    ParStream,
}

pub(crate) const ALL_MODES: [CopyMode; 4] = [
    CopyMode::Memcpy,
    CopyMode::Stream,
    CopyMode::ParMemcpy,
    CopyMode::ParStream,
];

/// `LUNA_DMABUF_COPY=memcpy|stream|par|parstream|bench`; `bench` перебирает
/// способы покадрово (для измерений). По умолчанию — `stream` (11× быстрее
/// memcpy на проверенном iGPU), при отсутствии SSE4.1 — memcpy.
pub(crate) fn mode_from_env() -> (CopyMode, bool) {
    match std::env::var("LUNA_DMABUF_COPY").as_deref() {
        Ok("stream") => (CopyMode::Stream, false),
        Ok("par") => (CopyMode::ParMemcpy, false),
        Ok("parstream") => (CopyMode::ParStream, false),
        Ok("bench") => (CopyMode::Memcpy, true),
        Ok("memcpy") => (CopyMode::Memcpy, false),
        _ => (CopyMode::Stream, false),
    }
}

#[derive(Clone, Copy)]
struct SendPtr(*const u8);
// SAFETY: указатель только читается, источник живёт дольше потоков (scope).
unsafe impl Send for SendPtr {}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn copy_stream(src: *const u8, dst: *mut u8, len: usize) {
    use std::arch::x86_64::*;
    let head = ((16 - (src as usize & 15)) & 15).min(len);
    unsafe {
        std::ptr::copy_nonoverlapping(src, dst, head);
        let mut i = head;
        while i + 64 <= len {
            let p = src.add(i) as *const __m128i;
            let a = _mm_stream_load_si128(p as *mut __m128i);
            let b = _mm_stream_load_si128(p.add(1) as *mut __m128i);
            let c = _mm_stream_load_si128(p.add(2) as *mut __m128i);
            let d = _mm_stream_load_si128(p.add(3) as *mut __m128i);
            let o = dst.add(i) as *mut __m128i;
            _mm_storeu_si128(o, a);
            _mm_storeu_si128(o.add(1), b);
            _mm_storeu_si128(o.add(2), c);
            _mm_storeu_si128(o.add(3), d);
            i += 64;
        }
        std::ptr::copy_nonoverlapping(src.add(i), dst.add(i), len - i);
    }
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn copy_stream(src: *const u8, dst: *mut u8, len: usize) {
    unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
}

fn has_sse41() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("sse4.1")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// # Safety
/// `src` читаем на `len` байт, пока функция выполняется.
unsafe fn copy_with(mode: CopyMode, src: *const u8, len: usize) -> Vec<u8> {
    let mut v: Vec<u8> = Vec::with_capacity(len);
    let dst = v.as_mut_ptr();
    let mode = if matches!(mode, CopyMode::Stream | CopyMode::ParStream) && !has_sse41() {
        CopyMode::Memcpy
    } else {
        mode
    };
    // SAFETY: dst — выделенная ёмкость len; по завершении все len байт записаны.
    unsafe {
        match mode {
            CopyMode::Memcpy => std::ptr::copy_nonoverlapping(src, dst, len),
            CopyMode::Stream => copy_stream(src, dst, len),
            CopyMode::ParMemcpy | CopyMode::ParStream => {
                let parts = 4usize;
                let chunk = (len / parts) & !63;
                let (s, d) = (SendPtr(src), SendPtr(dst as *const u8));
                std::thread::scope(|sc| {
                    for k in 0..parts {
                        let (s, d) = (s, d);
                        let from = k * chunk;
                        let n = if k == parts - 1 { len - from } else { chunk };
                        sc.spawn(move || {
                            let (s, d) = (s, d);
                            let (sp, dp) = (s.0.add(from), d.0.add(from) as *mut u8);
                            if mode == CopyMode::ParStream {
                                copy_stream(sp, dp, n)
                            } else {
                                std::ptr::copy_nonoverlapping(sp, dp, n)
                            }
                        });
                    }
                });
            }
        }
        v.set_len(len);
    }
    v
}

/// Обрамляет чтение dmabuf ioctl'ами синхронизации.
fn dmabuf_sync(fd: i32, end: bool) {
    #[repr(C)]
    struct DmaBufSync {
        flags: u64,
    }
    // _IOW('b', 0, struct dma_buf_sync)
    const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;
    const SYNC_READ: u64 = 1;
    const SYNC_END: u64 = 4;
    let arg = DmaBufSync {
        flags: SYNC_READ | if end { SYNC_END } else { 0 },
    };
    // SAFETY: fd принадлежит буферу PipeWire, живущему на время process().
    unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &arg) };
}

pub(crate) struct Copied {
    pub pixels: Vec<u8>,
    pub copy_ns: u64,
}

/// Копирует `need` байт кадра. Для dmabuf `pw_stream` память не отображает,
/// поэтому `mmap` делаем сами (на каждый кадр — осознанное упрощение прототипа).
pub(crate) fn copy_pixels(
    d: &mut Data,
    ty: DataType,
    off: usize,
    need: usize,
    mode: CopyMode,
) -> Option<Copied> {
    let fd = d.fd();
    let (maxsize, mapoffset) = {
        let r = d.as_raw();
        (r.maxsize as usize, r.mapoffset as libc::off_t)
    };
    if ty != DataType::DmaBuf {
        let raw = d.data()?;
        if off + need > raw.len() {
            return None;
        }
        let t = Instant::now();
        let pixels = raw[off..off + need].to_vec();
        return Some(Copied {
            pixels,
            copy_ns: t.elapsed().as_nanos() as u64,
        });
    }
    // Некоторые композиторы (niri) не заполняют maxsize: размер dmabuf узнаём у ядра.
    let mut len = maxsize;
    if off + need > len {
        // SAFETY: lseek на dmabuf fd безопасен; результат проверяется.
        let end = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
        if end > 0 {
            len = end as usize;
        }
    }
    if off + need > len {
        tracing::debug!(maxsize, len, off, need, "dmabuf меньше кадра");
        return None;
    }
    dmabuf_sync(fd, false);
    // SAFETY: fd — dmabuf буфера PipeWire, живой во время process(); отображение
    // только для чтения, снимается сразу после копирования.
    let out = unsafe {
        let p = libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            mapoffset,
        );
        if p == libc::MAP_FAILED {
            tracing::debug!(err = %std::io::Error::last_os_error(), len, "mmap dmabuf");
            None
        } else {
            let t = Instant::now();
            let pixels = copy_with(mode, (p as *const u8).add(off), need);
            let copy_ns = t.elapsed().as_nanos() as u64;
            libc::munmap(p, len);
            Some(Copied { pixels, copy_ns })
        }
    };
    dmabuf_sync(fd, true);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| (i.wrapping_mul(31) ^ (i >> 7)) as u8)
            .collect()
    }

    #[test]
    fn all_copy_modes_produce_identical_bytes() {
        // Размеры: пустой, не кратный 64/16, кратный, большой.
        for len in [0usize, 1, 15, 63, 64, 65, 1000, 4096, 7680 * 100 + 5] {
            let src = pattern(len + 3);
            for off in 0..3usize {
                let want = &src[off..off + len];
                for mode in ALL_MODES {
                    // SAFETY: src читаем на off+len байт.
                    let got = unsafe { copy_with(mode, src.as_ptr().add(off), len) };
                    assert_eq!(got, want, "mode {mode:?} len {len} off {off}");
                }
            }
        }
    }

    #[test]
    fn env_default_is_stream() {
        // Переменная в тестовом окружении не задана.
        if std::env::var_os("LUNA_DMABUF_COPY").is_none() {
            assert_eq!(mode_from_env(), (CopyMode::Stream, false));
        }
    }
}
