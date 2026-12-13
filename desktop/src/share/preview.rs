//! Перетворення реального кадру захоплення на зображення для Slint.
//! Жодних синтетичних кадрів: якщо дані кадру некоректні — повертається `None`.

use luna_capture_api::{FrameData, PixelFormat, VideoFrame};
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// Максимальна ширина попереднього перегляду (кадр зменшується найближчим сусідом).
pub const PREVIEW_MAX_WIDTH: u32 = 480;

pub fn render(frame: &VideoFrame) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let FrameData::Cpu(data) = &frame.data else {
        return None;
    };
    let (w, h, stride) = (
        frame.width as usize,
        frame.height as usize,
        frame.stride as usize,
    );
    if w == 0 || h == 0 || stride < w.checked_mul(4)? {
        return None;
    }
    if data.len() < stride.checked_mul(h - 1)?.checked_add(w * 4)? {
        return None;
    }
    let out_w = w.min(PREVIEW_MAX_WIDTH as usize);
    let out_h = (h * out_w / w).max(1);
    // Індекси каналів у пам'яті: (R, G, B).
    let (ri, gi, bi) = match frame.format {
        PixelFormat::Bgrx | PixelFormat::Bgra => (2, 1, 0),
        PixelFormat::Rgbx | PixelFormat::Rgba => (0, 1, 2),
        _ => return None,
    };
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(out_w as u32, out_h as u32);
    let pixels = out.make_mut_slice();
    for y in 0..out_h {
        let row = &data[(y * h / out_h) * stride..];
        for x in 0..out_w {
            let p = &row[(x * w / out_w) * 4..];
            pixels[y * out_w + x] = Rgba8Pixel {
                r: p[ri],
                g: p[gi],
                b: p[bi],
                a: 255,
            };
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use luna_capture_api::{Timestamp, TimestampQuality};

    fn frame(w: u32, h: u32, stride: u32, format: PixelFormat, data: Vec<u8>) -> VideoFrame {
        VideoFrame {
            pts: Timestamp {
                pts_ns: 0,
                quality: TimestampQuality::Arrival,
            },
            seq: 0,
            width: w,
            height: h,
            stride,
            format,
            data: FrameData::Cpu(data),
        }
    }

    #[test]
    fn converts_bgrx_and_respects_stride() {
        // 2×2, stride 12 (4 байти зайвих у кожному рядку).
        let mut d = vec![0u8; 24];
        d[0..4].copy_from_slice(&[10, 20, 30, 0]); // B,G,R,X
        d[12..16].copy_from_slice(&[1, 2, 3, 0]);
        let img = render(&frame(2, 2, 12, PixelFormat::Bgrx, d)).unwrap();
        assert_eq!((img.width(), img.height()), (2, 2));
        let px = img.as_slice();
        assert_eq!((px[0].r, px[0].g, px[0].b, px[0].a), (30, 20, 10, 255));
        assert_eq!((px[2].r, px[2].g, px[2].b), (3, 2, 1));
    }

    #[test]
    fn downscales_wide_frames() {
        let (w, h) = (1920u32, 1080u32);
        let d = vec![7u8; (w * h * 4) as usize];
        let img = render(&frame(w, h, w * 4, PixelFormat::Rgba, d)).unwrap();
        assert_eq!(img.width(), PREVIEW_MAX_WIDTH);
        assert_eq!(img.height(), 270);
    }

    #[test]
    fn rejects_truncated_data() {
        assert!(render(&frame(4, 4, 16, PixelFormat::Bgrx, vec![0; 10])).is_none());
        assert!(render(&frame(4, 4, 8, PixelFormat::Bgrx, vec![0; 64])).is_none());
        assert!(render(&frame(0, 4, 0, PixelFormat::Bgrx, vec![])).is_none());
    }
}
