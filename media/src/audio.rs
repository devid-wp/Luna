//! Звук: приведення до 48 кГц стерео та кодування Opus (кадри по 20 мс).

use std::time::Duration;

use luna_capture_api::AudioChunk;
use opus::{Application, Bitrate, Channels, Encoder};

const RATE: u32 = 48_000;
/// 20 мс звуку: 960 відліків на канал.
const FRAME_SAMPLES: usize = 960;
/// Тривалість одного пакета Opus.
pub const OPUS_FRAME: Duration = Duration::from_millis(20);
/// Якщо накопичилось більше (споживач відстав) — старе відкидаємо, щоб не наростала затримка.
const MAX_BUFFERED_FRAMES: usize = 25;

pub struct AudioEncoder {
    encoder: Encoder,
    /// Стерео, 48 кГц, чергування каналів.
    pending: Vec<f32>,
    /// Позиція наступного вихідного відліку у вхідних (для лінійного ресемплінгу).
    pos: f64,
    last: (f32, f32),
}

impl AudioEncoder {
    pub fn new() -> Result<Self, String> {
        let mut encoder =
            Encoder::new(RATE, Channels::Stereo, Application::Audio).map_err(|e| e.to_string())?;
        encoder
            .set_bitrate(Bitrate::Bits(128_000))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            encoder,
            pending: Vec::new(),
            pos: 0.0,
            last: (0.0, 0.0),
        })
    }

    /// Додає чанк і повертає всі готові 20-мілісекундні пакети Opus.
    pub fn push(&mut self, chunk: &AudioChunk) -> Vec<Vec<u8>> {
        self.resample_into_pending(chunk);
        let limit = MAX_BUFFERED_FRAMES * FRAME_SAMPLES * 2;
        if self.pending.len() > limit {
            let drop = self.pending.len() - limit;
            self.pending.drain(..drop);
        }
        let mut packets = Vec::new();
        let mut out = [0u8; 1500];
        while self.pending.len() >= FRAME_SAMPLES * 2 {
            let frame: Vec<f32> = self.pending.drain(..FRAME_SAMPLES * 2).collect();
            match self.encoder.encode_float(&frame, &mut out) {
                Ok(n) => packets.push(out[..n].to_vec()),
                Err(error) => tracing::warn!(%error, "не вдалося закодувати звук"),
            }
        }
        packets
    }

    fn resample_into_pending(&mut self, chunk: &AudioChunk) {
        let ch = chunk.channels.max(1) as usize;
        let frames = chunk.samples.len() / ch;
        if frames == 0 || chunk.sample_rate == 0 {
            return;
        }
        let stereo = |i: usize| -> (f32, f32) {
            let s = &chunk.samples[i * ch..(i + 1) * ch];
            if ch == 1 { (s[0], s[0]) } else { (s[0], s[1]) }
        };
        if chunk.sample_rate == RATE {
            self.pending.reserve(frames * 2);
            for i in 0..frames {
                let (l, r) = stereo(i);
                self.pending.push(l.clamp(-1.0, 1.0));
                self.pending.push(r.clamp(-1.0, 1.0));
            }
            self.last = stereo(frames - 1);
            self.pos = 0.0;
            return;
        }
        // Лінійна інтерполяція між сусідніми відліками; `pos` < 0 — між останнім відліком
        // попереднього чанка та першим цього.
        let step = chunk.sample_rate as f64 / RATE as f64;
        let mut pos = self.pos;
        while pos < (frames - 1) as f64 {
            let (a, b, t) = if pos < 0.0 {
                (self.last, stereo(0), (pos + 1.0) as f32)
            } else {
                let i = pos.floor() as usize;
                (stereo(i), stereo(i + 1), (pos - i as f64) as f32)
            };
            self.pending.push((a.0 + (b.0 - a.0) * t).clamp(-1.0, 1.0));
            self.pending.push((a.1 + (b.1 - a.1) * t).clamp(-1.0, 1.0));
            pos += step;
        }
        self.last = stereo(frames - 1);
        self.pos = pos - (frames - 1) as f64 - 1.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luna_capture_api::Timestamp;

    fn chunk(rate: u32, channels: u16, frames: u32, value: f32) -> AudioChunk {
        AudioChunk {
            pts: Timestamp {
                pts_ns: 0,
                quality: luna_capture_api::TimestampQuality::Arrival,
            },
            seq: 0,
            sample_rate: rate,
            channels,
            frames,
            samples: vec![value; (frames * channels as u32) as usize],
            discontinuity: false,
        }
    }

    #[test]
    fn produces_20ms_packets_at_48k() {
        let mut enc = AudioEncoder::new().unwrap();
        // 100 мс → рівно 5 пакетів.
        let packets = enc.push(&chunk(48_000, 2, 4800, 0.1));
        assert_eq!(packets.len(), 5);
        assert!(packets.iter().all(|p| !p.is_empty()));
    }

    #[test]
    fn resamples_44k1_mono_to_expected_duration() {
        let mut enc = AudioEncoder::new().unwrap();
        let mut total = 0;
        for _ in 0..50 {
            total += enc.push(&chunk(44_100, 1, 441, 0.2)).len(); // 10 мс × 50 = 500 мс
        }
        assert!((24..=25).contains(&total), "пакетів: {total}");
    }

    #[test]
    fn partial_frames_are_carried_over() {
        let mut enc = AudioEncoder::new().unwrap();
        assert!(enc.push(&chunk(48_000, 2, 500, 0.0)).is_empty());
        assert_eq!(enc.push(&chunk(48_000, 2, 500, 0.0)).len(), 1);
    }
}
