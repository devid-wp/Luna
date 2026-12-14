//! Відео: зменшення кадру, BGRA→I420 і кодування H.264 (OpenH264).

use luna_capture_api::{FrameData, PixelFormat, VideoFrame};
use openh264::OpenH264API;
use openh264::Timestamp;
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, Profile, RateControlMode, UsageType,
    VuiConfig,
};
use openh264::formats::YUVSource;

/// Обмеження розміру й швидкості потоку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoLimits {
    pub max_width: u32,
    pub max_height: u32,
    pub bitrate_bps: u32,
    /// Скільки кадрів за секунду подається кодувальнику. OpenH264 цього ліміту сам
    /// не дотримується: зайві кадри відкидає [`crate::MediaHub`] ще до перетворення.
    pub fps: u32,
}

/// Профіль якості демонстрації — єдиний вибір, який бачить учитель.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoProfile {
    /// 1920×1080, 30 к/с, до 6 Мбіт/с на учня.
    #[default]
    Full,
    /// 1280×720, 30 к/с, до 4 Мбіт/с: для слабкого Wi-Fi або багатьох учнів.
    Economy,
}

impl VideoProfile {
    pub fn limits(self) -> VideoLimits {
        match self {
            Self::Full => VideoLimits {
                max_width: 1920,
                max_height: 1080,
                bitrate_bps: 6_000_000,
                fps: 30,
            },
            Self::Economy => VideoLimits {
                max_width: 1280,
                max_height: 720,
                bitrate_bps: 4_000_000,
                fps: 30,
            },
        }
    }
}

impl Default for VideoLimits {
    fn default() -> Self {
        VideoProfile::Full.limits()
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

/// Скільки потоків ділять перетворення одного кадру (смуги рядків).
fn conversion_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 4)
}

/// Перетворює кадр захоплення на I420 потрібного розміру. `None` — формат не підтримано.
///
/// Один прохід: кожен вихідний піксель обчислюється один раз (при зменшенні — середнє
/// блоку 2×2 джерела), з тих самих значень береться кольоровість блоку 2×2 виходу.
/// Кадр ділиться на смуги рядків, які обробляються паралельно.
pub fn convert(frame: &VideoFrame, limits: &VideoLimits) -> Option<Yuv> {
    let FrameData::Cpu(data) = &frame.data else {
        return None;
    };
    if frame.width < 2 || frame.height < 2 {
        return None;
    }
    let (sw, sh) = (frame.width as usize, frame.height as usize);
    let stride = frame.stride as usize;
    if stride < sw * 4 || data.len() < stride * (sh - 1) + sw * 4 {
        return None;
    }
    // Зміщення каналів у пікселі: індекси R, G, B у чотирьох байтах.
    let channels = match frame.format {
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
    let src = Source {
        data,
        stride,
        sw,
        sh,
        channels,
        down: ow < sw || oh < sh,
        xs: (0..ow).map(|x| (x * sw / ow).min(sw - 1)).collect(),
        ys: (0..oh).map(|y| (y * sh / oh).min(sh - 1)).collect(),
    };
    // Смуги з парною кількістю рядків: кольоровість рахується блоками 2×2.
    let pairs = oh / 2;
    let threads = conversion_threads().min(pairs.max(1));
    let pairs_per_band = pairs.div_ceil(threads);
    let half = ow / 2;
    std::thread::scope(|scope| {
        let mut y_rest = &mut yuv.y[..];
        let mut u_rest = &mut yuv.u[..];
        let mut v_rest = &mut yuv.v[..];
        let mut first_pair = 0;
        while first_pair < pairs {
            let n = pairs_per_band.min(pairs - first_pair);
            let (yb, yr) = y_rest.split_at_mut(n * 2 * ow);
            let (ub, ur) = u_rest.split_at_mut(n * half);
            let (vb, vr) = v_rest.split_at_mut(n * half);
            (y_rest, u_rest, v_rest) = (yr, ur, vr);
            let src = &src;
            let mut band = move || src.band(first_pair, yb, ub, vb, ow);
            if first_pair + n >= pairs {
                band(); // остання смуга — у поточному потоці
            } else {
                scope.spawn(band);
            }
            first_pair += n;
        }
    });
    Some(yuv)
}

/// Джерело перетворення: дані кадру й відповідність вихідних координат вхідним.
struct Source<'a> {
    data: &'a [u8],
    stride: usize,
    sw: usize,
    sh: usize,
    channels: (usize, usize, usize),
    down: bool,
    xs: Vec<usize>,
    ys: Vec<usize>,
}

impl Source<'_> {
    #[inline(always)]
    fn rgb(&self, x: usize, y: usize) -> (i32, i32, i32) {
        let (ri, gi, bi) = self.channels;
        let d = self.data;
        let o = y * self.stride + x * 4;
        if self.down {
            let o10 = y * self.stride + (x + 1).min(self.sw - 1) * 4;
            let o01 = (y + 1).min(self.sh - 1) * self.stride + x * 4;
            let o11 = (y + 1).min(self.sh - 1) * self.stride + (x + 1).min(self.sw - 1) * 4;
            let avg = |i: usize| {
                (d[o + i] as i32 + d[o10 + i] as i32 + d[o01 + i] as i32 + d[o11 + i] as i32 + 2)
                    >> 2
            };
            (avg(ri), avg(gi), avg(bi))
        } else {
            (d[o + ri] as i32, d[o + gi] as i32, d[o + bi] as i32)
        }
    }

    /// Пари вихідних рядків починаючи з `first_pair`: заповнює Y, U, V своєї смуги.
    fn band(&self, first_pair: usize, y: &mut [u8], u: &mut [u8], v: &mut [u8], ow: usize) {
        let half = ow / 2;
        let luma =
            |(r, g, b): (i32, i32, i32)| (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
        for (pair, (urow, vrow)) in u
            .chunks_exact_mut(half)
            .zip(v.chunks_exact_mut(half))
            .enumerate()
        {
            let oy = (first_pair + pair) * 2;
            let (sy0, sy1) = (self.ys[oy], self.ys[oy + 1]);
            let rows = &mut y[pair * 2 * ow..(pair * 2 + 2) * ow];
            let (y0, y1) = rows.split_at_mut(ow);
            for cx in 0..half {
                let (sx0, sx1) = (self.xs[cx * 2], self.xs[cx * 2 + 1]);
                let p = [
                    self.rgb(sx0, sy0),
                    self.rgb(sx1, sy0),
                    self.rgb(sx0, sy1),
                    self.rgb(sx1, sy1),
                ];
                y0[cx * 2] = luma(p[0]);
                y0[cx * 2 + 1] = luma(p[1]);
                y1[cx * 2] = luma(p[2]);
                y1[cx * 2 + 1] = luma(p[3]);
                let r = (p[0].0 + p[1].0 + p[2].0 + p[3].0 + 2) >> 2;
                let g = (p[0].1 + p[1].1 + p[2].1 + p[3].1 + 2) >> 2;
                let b = (p[0].2 + p[1].2 + p[2].2 + p[3].2 + 2) >> 2;
                urow[cx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                vrow[cx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
            }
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
            // Low: на «важкому» відео 1080p — 23 мс на кадр замість 35 при тій самій
            // якості за бітрейтом (examples/encoder_bench.rs); 30 к/с вміщуються.
            .complexity(Complexity::Low)
            // Для екранного вмісту OpenH264 їх не підтримує й вимикає сам (з попередженням).
            .adaptive_quantization(false)
            .background_detection(false)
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
