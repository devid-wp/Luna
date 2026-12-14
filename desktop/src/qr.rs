//! Локальна генерація QR-коду (крейт `qrcode`, без мережі й без зовнішніх API).
//!
//! QR малюється в RGBA-буфер, який Slint показує як `Image` із `image-rendering: pixelated`
//! (різкі квадрати модулів за будь-якого масштабу).

use qrcode::{Color, EcLevel, QrCode};
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// Тиха зона навколо коду в модулях (мінімум за специфікацією — 4).
const QUIET_ZONE: usize = 4;
/// Бажана мінімальна сторона растра в пікселях: більший буфер не розмивається при збільшенні.
const TARGET_PX: usize = 512;

const DARK: Rgba8Pixel = Rgba8Pixel::new(0, 0, 0, 255);
const LIGHT: Rgba8Pixel = Rgba8Pixel::new(255, 255, 255, 255);

/// Квадратна матриця модулів: `true` — темний.
struct Matrix {
    side: usize,
    dark: Vec<bool>,
}

fn encode(text: &str) -> Option<Matrix> {
    // Рівень M: добрий компроміс між щільністю та стійкістю до відблисків екрана.
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).ok()?;
    let side = code.width();
    let dark = code
        .to_colors()
        .into_iter()
        .map(|c| c == Color::Dark)
        .collect();
    Some(Matrix { side, dark })
}

/// Будує чорно-біле зображення QR-коду з тихою зоною. `None`, якщо текст не вміщається в QR.
pub fn render(text: &str) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let matrix = encode(text)?;
    let modules = matrix.side + 2 * QUIET_ZONE;
    let scale = (TARGET_PX / modules).max(1);
    let px = modules * scale;
    let width = u32::try_from(px).ok()?;

    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, width);
    let pixels = buffer.make_mut_slice();
    for (i, pixel) in pixels.iter_mut().enumerate() {
        let (mx, my) = ((i % px) / scale, (i / px) / scale);
        let inside = (QUIET_ZONE..QUIET_ZONE + matrix.side).contains(&mx)
            && (QUIET_ZONE..QUIET_ZONE + matrix.side).contains(&my);
        let dark = inside && matrix.dark[(my - QUIET_ZONE) * matrix.side + (mx - QUIET_ZONE)];
        *pixel = if dark { DARK } else { LIGHT };
    }
    Some(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(buffer: &SharedPixelBuffer<Rgba8Pixel>) -> Vec<String> {
        let (w, h) = (buffer.width() as usize, buffer.height() as usize);
        let pixels = buffer.as_slice();
        let mut img = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| pixels[y * w + x].r);
        img.detect_grids()
            .into_iter()
            .map(|grid| grid.decode().expect("QR має декодуватись").1)
            .collect()
    }

    #[test]
    fn qr_roundtrips_the_exact_url() {
        for url in [
            "http://192.168.1.5:8080",
            "http://10.0.0.17:49321",
            "http://192.168.50.1:8080",
        ] {
            let buffer = render(url).expect("QR має згенеруватись");
            assert_eq!(decode(&buffer), vec![url.to_owned()]);
        }
    }

    #[test]
    fn image_is_square_large_enough_and_has_quiet_zone() {
        let buffer = render("http://192.168.1.5:8080").unwrap();
        assert_eq!(buffer.width(), buffer.height());
        assert!(buffer.width() >= 300, "мало пікселів: {}", buffer.width());
        let w = buffer.width() as usize;
        let pixels = buffer.as_slice();
        // Усі пікселі першого рядка (тиха зона) білі, а чорні й білі присутні в зображенні.
        assert!(pixels[..w].iter().all(|p| *p == LIGHT));
        assert!(pixels.contains(&DARK));
    }

    #[test]
    fn different_addresses_give_different_images() {
        let a = render("http://192.168.1.5:8080").unwrap();
        let b = render("http://192.168.1.6:8080").unwrap();
        assert_ne!(a.as_slice(), b.as_slice());
    }

    #[test]
    fn oversized_text_is_rejected_instead_of_panicking() {
        assert!(render(&"x".repeat(10_000)).is_none());
    }

    #[test]
    fn wifi_qr_roundtrips_with_escaping() {
        for (ssid, password) in [
            ("Luna-Classroom", "kq7m-Xr4p-T9vh"),
            ("Клас 7-Б; фізика", r#"p:w;d,\"x"#),
        ] {
            let payload = luna_network::wifi_qr::payload(ssid, password);
            let buffer = render(&payload).expect("QR мережі має згенеруватись");
            let decoded = decode(&buffer);
            assert_eq!(decoded, vec![payload.clone()]);
            assert!(decoded[0].starts_with("WIFI:T:WPA;S:") && decoded[0].ends_with(";;"));
        }
    }
}
