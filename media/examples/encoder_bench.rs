//! Вимірювання конвеєра «перетворення → H.264» на синтетичному, але реалістичному
//! вмісті: «робочий стіл» із текстом і вікно, в якому щокадру змінюється «відео».
//!
//!   cargo run --release -p luna-media --example encoder_bench
//!
//! Рахуються кадри, які кодувальник **справді видав** (пропущені ним не рахуються),
//! час перетворення й кодування на кадр і фактичний бітрейт.
//! Це синтетичний тест: він не замінює вимірювання на справжньому екрані й телефоні.

use std::time::{Duration, Instant};

use luna_capture_api::{FrameData, PixelFormat, Timestamp, TimestampQuality, VideoFrame};
use luna_media::video::{VideoEncoder, VideoLimits, VideoProfile, convert};

/// Кадр «робочого столу» `w×h`: статичний текст + вікно з рухомим вмістом.
/// `grain` — амплітуда щокадрового шуму у вікні (0 — плавна анімація,
/// 40 — «важке» відео з дрібними деталями, яке погано стискається).
fn desktop(w: u32, h: u32, t: u32, grain: u32) -> VideoFrame {
    let (wu, hu) = (w as usize, h as usize);
    let mut d = vec![0u8; wu * hu * 4];
    // Вікно «відео» — центральні 2/3 ширини.
    let (vx0, vy0, vx1, vy1) = (wu / 6, hu / 6, wu * 5 / 6, hu * 5 / 6);
    for y in 0..hu {
        for x in 0..wu {
            let o = (y * wu + x) * 4;
            let (r, g, b) = if x >= vx0 && x < vx1 && y >= vy0 && y < vy1 {
                // Плавний рух + дрібна текстура, що зсувається щокадру (як у справжньому відео).
                let fx = x as u32 + t * 7;
                let fy = y as u32 + t * 3;
                let tex = ((fx.wrapping_mul(2654435761) ^ fy.wrapping_mul(40503)) >> 27) as u8;
                let n = (x as u32 ^ (y as u32).wrapping_mul(7919) ^ t.wrapping_mul(104729))
                    .wrapping_mul(2654435761)
                    >> 24;
                let tex = tex.saturating_add((n * grain / 256) as u8);
                (
                    ((fx / 4) % 256) as u8 / 2 + tex,
                    ((fy / 3) % 256) as u8 / 2 + tex,
                    (((fx + fy) / 5) % 256) as u8 / 2,
                )
            } else if (y / 18) % 2 == 0 && ((x / 9) * 7 + y / 18) % 5 != 0 && (x % 9) < 6 {
                (30, 30, 30) // «літери»
            } else {
                (245, 245, 240)
            };
            d[o] = b;
            d[o + 1] = g;
            d[o + 2] = r;
            d[o + 3] = 255;
        }
    }
    VideoFrame {
        pts: Timestamp {
            pts_ns: 0,
            quality: TimestampQuality::Arrival,
        },
        seq: t as u64,
        width: w,
        height: h,
        stride: w * 4,
        format: PixelFormat::Bgrx,
        data: FrameData::Cpu(d),
    }
}

fn run(name: &str, src: (u32, u32), limits: VideoLimits, input_fps: u32, seconds: u32, grain: u32) {
    let n = input_fps * seconds;
    // Кадри генеруються заздалегідь, щоб не міряти генератор.
    let frames: Vec<VideoFrame> = (0..30).map(|t| desktop(src.0, src.1, t, grain)).collect();
    let first = convert(&frames[0], &limits).expect("формат");
    let mut enc = VideoEncoder::new((first.width, first.height), limits).expect("кодувальник");
    let (mut conv, mut code, mut max_code) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    let (mut emitted, mut bytes) = (0u32, 0usize);
    enc.force_keyframe();
    for i in 0..n {
        let f = &frames[(i % 30) as usize];
        let t = Instant::now();
        let yuv = convert(f, &limits).expect("формат");
        conv += t.elapsed();
        let t = Instant::now();
        let out = enc
            .encode(&yuv, (i as u64) * 1000 / input_fps as u64)
            .expect("кодування");
        let dt = t.elapsed();
        code += dt;
        max_code = max_code.max(dt);
        if !out.is_empty() {
            emitted += 1;
            bytes += out.len();
        }
    }
    let per = |d: Duration| d.as_secs_f64() * 1e3 / n as f64;
    println!(
        "{name:<34} вхід {input_fps} к/с → видано {:>5.1} к/с | перетв. {:>4.1} мс | кодув. {:>5.1} мс (макс {:>5.1}) | {:>5.2} Мбіт/с",
        emitted as f64 / seconds as f64,
        per(conv),
        per(code),
        max_code.as_secs_f64() * 1e3,
        bytes as f64 * 8.0 / seconds as f64 / 1e6,
    );
}

fn main() {
    let src = (1920, 1080);
    let base = VideoLimits::default();
    println!(
        "Джерело {}×{}, 10 с вмісту; ліміти за замовчуванням: {}×{}, {} к/с, {} Мбіт/с",
        src.0,
        src.1,
        base.max_width,
        base.max_height,
        base.fps,
        base.bitrate_bps / 1_000_000
    );
    for (name, limits) in [
        (
            "профіль «Висока якість» (1080p)",
            VideoProfile::Full.limits(),
        ),
        ("профіль «Економний» (720p)", VideoProfile::Economy.limits()),
        (
            "для порівняння: 1080p, 4 Мбіт/с",
            VideoLimits {
                bitrate_bps: 4_000_000,
                ..base
            },
        ),
    ] {
        for grain in [0, 40] {
            let label = format!(
                "{name}, {}",
                if grain == 0 {
                    "анімація"
                } else {
                    "«важке» відео"
                }
            );
            run(&label, src, limits, 30, 10, grain);
        }
    }
}
