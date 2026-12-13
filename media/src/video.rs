//! Відео: зменшення кадру, BGRA→I420 і кодування H.264 (OpenH264).

use luna_capture_api::{FrameData, PixelFormat, VideoFrame};
use openh264::OpenH264API;
use openh264::Timestamp;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, Profile, RateControlMode, UsageType, VuiConfig,
};
use openh264::formats::YUVSource;

/// Обмеження розміру й швидкості потоку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoLimits {
    pub max_width: u32,
    pub max_height: u32,
    pub bitrate_bps: u32,
    pub fps: u32,
}

impl Default for VideoLimits {
    fn default() -> Self {
        Self {
            max_width: 1920,
            max_height: 1080,
            bitrate_bps: 4_000_000,
            fps: 30,
        }
    }
}

/// Кадр у форматі I420 (BT.601, обмежений діапазон — так його розуміє браузер за замовчуванням).
#[derive(Clone)]
pub struct Yuv {
    pub width: usize,
    pub height: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl YUVSource for Yuv {
    fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.width, self.width / 2, self.width / 2)
    }
    fn y(&self) -> &[u8] {
        &self.y
    }
    fn u(&self) -> &[u8] {
        &self.u
    }
    fn v(&self) -> &[u8] {
        &self.v
    }
}

/// Розмір вихідного кадру: вписується в ліміти зі збереженням пропорцій, сторони парні.
pub fn output_size(w: u32, h: u32, limits: &VideoLimits) -> (usize, usize) {
    let scale = (limits.max_width as f64 / w as f64)
        .min(limits.max_height as f64 / h as f64)
        .min(1.0);
    let even = |v: f64| ((v.round() as usize).max(2)) & !1;
    (even(w as f64 * scale), even(h as f64 * scale))
}

/// Перетворює кадр захоплення на I420 потрібного розміру. `None` — формат не підтримано.
pub fn convert(frame: &VideoFrame, limits: &VideoLimits) -> Option<Yuv> {
    let FrameData::Cpu(data) = &frame.data else {
        return None;
    };
    if frame.width < 2 || frame.height < 2 {
        return None;
    }
    let (sw, sh) = (frame.width as usize, frame.height as usize);
    let stride = frame.stride as usize;
    if data.len() < stride * (sh - 1) + sw * 4 {
        return None;
    }
    // Зміщення каналів у пікселі: індекси R, G, B у чотирьох байтах.
    let (ri, gi, bi) = match frame.format {
        PixelFormat::Bgrx | PixelFormat::Bgra => (2, 1, 0),
        PixelFormat::Rgbx | PixelFormat::Rgba => (0, 1, 2),
        _ => return None,
    };
    let (ow, oh) = output_size(frame.width, frame.height, limits);
    let mut yuv = Yuv {
        width: ow,
        height: oh,
        y: vec![0; ow * oh],
        u: vec![0; ow * oh / 4],
        v: vec![0; ow * oh / 4],
    };
    if ow == sw && oh == sh {
        convert_same_size(data, stride, (ri, gi, bi), &mut yuv);
        return Some(yuv);
    }
    // Координати вихідних пікселів у джерелі (фіксована кома 16.16): кожен піксель —
    // середнє блоку 2×2 при зменшенні (для 1:1 береться один піксель).
    let down = ow < sw || oh < sh;
    let xs: Vec<usize> = (0..ow).map(|x| (x * sw / ow).min(sw - 1)).collect();
    let rgb_at = |x: usize, y: usize| -> (i32, i32, i32) {
        let o = y * stride + x * 4;
        if down {
            let x1 = (x + 1).min(sw - 1);
            let y1 = (y + 1).min(sh - 1);
            let o10 = y * stride + x1 * 4;
            let o01 = y1 * stride + x * 4;
            let o11 = y1 * stride + x1 * 4;
            let avg = |i: usize| {
                (data[o + i] as i32
                    + data[o10 + i] as i32
                    + data[o01 + i] as i32
                    + data[o11 + i] as i32
                    + 2)
                    >> 2
            };
            (avg(ri), avg(gi), avg(bi))
        } else {
            (
                data[o + ri] as i32,
                data[o + gi] as i32,
                data[o + bi] as i32,
            )
        }
    };
    for oy in 0..oh {
        let sy = (oy * sh / oh).min(sh - 1);
        let row = &mut yuv.y[oy * ow..(oy + 1) * ow];
        for (ox, out) in row.iter_mut().enumerate() {
            let (r, g, b) = rgb_at(xs[ox], sy);
            *out = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
        }
    }
    // Кольоровість: середнє чотирьох вихідних пікселів (беремо з джерела тими самими координатами).
    for cy in 0..oh / 2 {
        let sy0 = ((cy * 2) * sh / oh).min(sh - 1);
        let sy1 = ((cy * 2 + 1) * sh / oh).min(sh - 1);
        for cx in 0..ow / 2 {
            let sx0 = xs[cx * 2];
            let sx1 = xs[cx * 2 + 1];
            let p = [
                rgb_at(sx0, sy0),
                rgb_at(sx1, sy0),
                rgb_at(sx0, sy1),
                rgb_at(sx1, sy1),
            ];
            let (r, g, b) = p
                .iter()
                .fold((0, 0, 0), |a, c| (a.0 + c.0, a.1 + c.1, a.2 + c.2));
            let (r, g, b) = ((r + 2) >> 2, (g + 2) >> 2, (b + 2) >> 2);
            yuv.u[cy * (ow / 2) + cx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
            yuv.v[cy * (ow / 2) + cx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
        }
    }
    Some(yuv)
}

/// Швидкий шлях без масштабування (типовий для екранів до 1080p): один прохід по парах рядків.
fn convert_same_size(
    data: &[u8],
    stride: usize,
    (ri, gi, bi): (usize, usize, usize),
    yuv: &mut Yuv,
) {
    let (w, h) = (yuv.width, yuv.height);
    let y_of = |p: &[u8]| -> i32 {
        ((66 * p[ri] as i32 + 129 * p[gi] as i32 + 25 * p[bi] as i32 + 128) >> 8) + 16
    };
    for cy in 0..h / 2 {
        let row0 = &data[(cy * 2) * stride..(cy * 2) * stride + w * 4];
        let row1 = &data[(cy * 2 + 1) * stride..(cy * 2 + 1) * stride + w * 4];
        let (y0, y1) = yuv.y[cy * 2 * w..(cy * 2 + 2) * w].split_at_mut(w);
        let urow = &mut yuv.u[cy * (w / 2)..(cy + 1) * (w / 2)];
        let vrow = &mut yuv.v[cy * (w / 2)..(cy + 1) * (w / 2)];
        for cx in 0..w / 2 {
            let px = [
                &row0[cx * 8..cx * 8 + 4],
                &row0[cx * 8 + 4..cx * 8 + 8],
                &row1[cx * 8..cx * 8 + 4],
                &row1[cx * 8 + 4..cx * 8 + 8],
            ];
            y0[cx * 2] = y_of(px[0]) as u8;
            y0[cx * 2 + 1] = y_of(px[1]) as u8;
            y1[cx * 2] = y_of(px[2]) as u8;
            y1[cx * 2 + 1] = y_of(px[3]) as u8;
            let (mut r, mut g, mut b) = (2, 2, 2);
            for p in px {
                r += p[ri] as i32;
                g += p[gi] as i32;
                b += p[bi] as i32;
            }
            let (r, g, b) = (r >> 2, g >> 2, b >> 2);
            urow[cx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
            vrow[cx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
        }
    }
}

/// Кодувальник H.264 для демонстрації екрана (Constrained Baseline, потік Annex B).
pub struct VideoEncoder {
    encoder: Encoder,
    limits: VideoLimits,
    size: (usize, usize),
}

impl VideoEncoder {
    pub fn new(size: (usize, usize), limits: VideoLimits) -> Result<Self, String> {
        let config = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(limits.bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(limits.fps as f32))
            .profile(Profile::Baseline)
            .skip_frames(true)
            .vui(VuiConfig::bt601());
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| format!("{e}"))?;
        Ok(Self {
            encoder,
            limits,
            size,
        })
    }

    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    pub fn limits(&self) -> VideoLimits {
        self.limits
    }

    /// Наступний кадр буде ключовим (IDR).
    pub fn force_keyframe(&mut self) {
        self.encoder.force_intra_frame();
    }

    /// Кодує кадр; порожній результат означає, що кодувальник пропустив кадр.
    pub fn encode(&mut self, yuv: &Yuv, millis: u64) -> Result<Vec<u8>, String> {
        let stream = self
            .encoder
            .encode_at(yuv, Timestamp::from_millis(millis))
            .map_err(|e| format!("{e}"))?;
        Ok(stream.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luna_capture_api::Timestamp as CaptureTs;

    pub fn frame(w: u32, h: u32, rgb: (u8, u8, u8)) -> VideoFrame {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            data.extend_from_slice(&[rgb.2, rgb.1, rgb.0, 255]); // BGRA
        }
        VideoFrame {
            pts: CaptureTs {
                pts_ns: 0,
                quality: luna_capture_api::TimestampQuality::Arrival,
            },
            seq: 0,
            width: w,
            height: h,
            stride: w * 4,
            format: PixelFormat::Bgra,
            data: FrameData::Cpu(data),
        }
    }

    #[test]
    fn output_size_fits_and_is_even() {
        let l = VideoLimits::default();
        assert_eq!(output_size(1280, 720, &l), (1280, 720));
        assert_eq!(output_size(3840, 2160, &l), (1920, 1080));
        assert_eq!(output_size(2560, 1600, &l), (1728, 1080));
        let (w, h) = output_size(1001, 333, &l);
        assert!(w % 2 == 0 && h % 2 == 0);
    }

    #[test]
    fn converts_primary_colours() {
        let l = VideoLimits::default();
        let red = convert(&frame(64, 64, (255, 0, 0)), &l).unwrap();
        assert!(
            (red.y[0] as i32 - 82).abs() <= 2,
            "Y червоного {}",
            red.y[0]
        );
        assert!(red.v[0] > 200 && red.u[0] < 100);
        let white = convert(&frame(64, 64, (255, 255, 255)), &l).unwrap();
        assert!(white.y[0] >= 234 && (white.u[0] as i32 - 128).abs() <= 1);
    }

    #[test]
    fn row_padding_does_not_change_result() {
        // Рядки з додатковими байтами в кінці (stride > ширина×4) дають той самий результат.
        let l = VideoLimits::default();
        let mut f = frame(64, 48, (0, 0, 0));
        if let FrameData::Cpu(d) = &mut f.data {
            for (i, b) in d.iter_mut().enumerate() {
                *b = (i * 37 % 251) as u8;
            }
        }
        let fast = convert(&f, &l).unwrap();
        let mut padded = f.clone();
        let FrameData::Cpu(d) = &f.data else {
            unreachable!()
        };
        let mut p = Vec::new();
        for row in d.chunks(64 * 4) {
            p.extend_from_slice(row);
            p.extend_from_slice(&[0; 16]);
        }
        padded.stride = 64 * 4 + 16;
        padded.data = FrameData::Cpu(p);
        let slow = convert(&padded, &l).unwrap();
        assert_eq!(fast.y, slow.y);
        assert_eq!(fast.u, slow.u);
        assert_eq!(fast.v, slow.v);
    }

    #[test]
    fn downscale_keeps_colour() {
        let l = VideoLimits {
            max_width: 32,
            max_height: 32,
            ..VideoLimits::default()
        };
        let y = convert(&frame(128, 128, (0, 0, 255)), &l).unwrap();
        assert_eq!((y.width, y.height), (32, 32));
        assert!(y.u[0] > 200, "синій має високий U");
    }

    #[test]
    fn encodes_annex_b_keyframe() {
        let l = VideoLimits::default();
        let yuv = convert(&frame(320, 240, (30, 120, 200)), &l).unwrap();
        let mut enc = VideoEncoder::new((yuv.width, yuv.height), l).unwrap();
        enc.force_keyframe();
        let bytes = enc.encode(&yuv, 0).unwrap();
        assert!(bytes.starts_with(&[0, 0, 0, 1]), "потік Annex B");
        // SPS (7) і IDR (5) у першому кадрі.
        let kinds: Vec<u8> = bytes
            .windows(5)
            .filter(|w| w[..4] == [0, 0, 0, 1])
            .map(|w| w[4] & 0x1f)
            .collect();
        assert!(kinds.contains(&7) && kinds.contains(&5), "{kinds:?}");
    }

    /// Ручна оцінка швидкості: `cargo test --release -p luna-media -- --ignored --nocapture`.
    #[test]
    #[ignore = "вимірювання, а не перевірка"]
    fn bench_1080p() {
        let l = VideoLimits::default();
        let mut f = frame(1920, 1080, (10, 10, 10));
        if let FrameData::Cpu(d) = &mut f.data {
            for (i, b) in d.iter_mut().enumerate() {
                *b = (i.wrapping_mul(2654435761) >> 13) as u8; // шум — найгірший випадок
            }
        }
        let mut enc = VideoEncoder::new((1920, 1080), l).unwrap();
        let n = 30;
        let (mut conv, mut encode) = (0.0, 0.0);
        for i in 0..n {
            let t = std::time::Instant::now();
            let yuv = convert(&f, &l).unwrap();
            conv += t.elapsed().as_secs_f64();
            let t = std::time::Instant::now();
            let bytes = enc.encode(&yuv, i * 33).unwrap();
            encode += t.elapsed().as_secs_f64();
            if i == n - 1 {
                eprintln!("розмір кадру: {} КБ", bytes.len() / 1024);
            }
        }
        eprintln!(
            "1080p: перетворення {:.1} мс, кодування {:.1} мс на кадр",
            conv / n as f64 * 1e3,
            encode / n as f64 * 1e3
        );
    }
}
