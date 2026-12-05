//! Text out of pixels: QR payloads (every platform) and OCR (Windows).

/// The payload of the first QR code in an RGBA frame.
pub fn decode_qr(rgba: &[u8], width: u32, height: u32) -> Option<String> {
    if rgba.len() < (width as usize) * (height as usize) * 4 {
        return None;
    }
    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(width as usize, height as usize, |x, y| {
            let i = (y * width as usize + x) * 4;
            let [r, g, b] = [rgba[i], rgba[i + 1], rgba[i + 2]].map(u32::from);
            ((r * 299 + g * 587 + b * 114) / 1000) as u8
        });
    prepared
        .detect_grids()
        .into_iter()
        .find_map(|grid| grid.decode().ok().map(|(_, content)| content))
}

/// Whether a payload is a web link the toast can open.
pub fn is_url(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && !lower.contains(char::is_whitespace)
}

/// Recognised lines joined for the clipboard: one line per row, trailing
/// spaces dropped, blank lines at either end removed.
pub fn join_lines<I, S>(lines: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let lines: Vec<String> = lines
        .into_iter()
        .map(|line| line.as_ref().trim_end().to_owned())
        .collect();
    let start = lines.iter().position(|line| !line.trim().is_empty());
    let end = lines.iter().rposition(|line| !line.trim().is_empty());
    match (start, end) {
        (Some(start), Some(end)) => lines[start..=end].join("\n"),
        _ => String::new(),
    }
}

/// OCR with the user's profile languages, English when none has a model.
/// Returns the recognised lines, top to bottom.
#[cfg(windows)]
pub fn recognize_text(rgba: &[u8], width: u32, height: u32) -> Result<Vec<String>, String> {
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    use windows::core::HSTRING;

    let run = || -> windows::core::Result<Vec<String>> {
        // Already initialised is fine; WinRT activation only needs some apartment.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // WinRT refuses anything wider or taller than its limit, so a
        // panorama is scaled down to fit, keeping its aspect.
        let limit = OcrEngine::MaxImageDimension()?;
        let (mut bgra, width, height) = if width.max(height) > limit {
            let scale = f64::from(limit) / f64::from(width.max(height));
            let fit_w = ((f64::from(width) * scale).floor() as u32).clamp(1, limit);
            let fit_h = ((f64::from(height) * scale).floor() as u32).clamp(1, limit);
            let source =
                image::RgbaImage::from_raw(width, height, rgba.to_vec()).ok_or_else(|| {
                    windows::core::Error::new(
                        windows::core::HRESULT(-2147024809),
                        "frame size mismatch",
                    )
                })?;
            let fitted = image::imageops::resize(
                &source,
                fit_w,
                fit_h,
                image::imageops::FilterType::Triangle,
            );
            (fitted.into_raw(), fit_w, fit_h)
        } else {
            (rgba.to_vec(), width, height)
        };
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let writer = DataWriter::new()?;
        writer.WriteBytes(&bgra)?;
        let buffer = writer.DetachBuffer()?;
        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            width as i32,
            height as i32,
            BitmapAlphaMode::Premultiplied,
        )?;
        let engine = match OcrEngine::TryCreateFromUserProfileLanguages() {
            Ok(engine) => engine,
            Err(_) => OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(
                &HSTRING::from("en-US"),
            )?)?,
        };
        let result = engine.RecognizeAsync(&bitmap)?.get()?;
        result
            .Lines()?
            .into_iter()
            .map(|line| line.Text().map(|text| text.to_string()))
            .collect()
    };
    run().map_err(|error| error.message())
}

#[cfg(not(windows))]
pub fn recognize_text(_rgba: &[u8], _width: u32, _height: u32) -> Result<Vec<String>, String> {
    Err("text recognition is not available on this platform".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_keep_breaks_and_drop_edge_blanks() {
        assert_eq!(join_lines(["", "Hello  ", "world", " "]), "Hello\nworld");
        assert_eq!(join_lines(["a", "", "b"]), "a\n\nb");
        assert_eq!(join_lines(Vec::<String>::new()), "");
    }

    #[test]
    fn urls_are_recognised() {
        assert!(is_url("https://example.com/a"));
        assert!(!is_url("example.com"));
        assert!(!is_url("https://a b"));
    }

    #[test]
    fn qr_decodes_from_a_generated_png() {
        let code = qrcode::QrCode::new(b"https://rapidcap.app/qr").unwrap();
        let modules = code.width();
        let scale = 8;
        let quiet = 4;
        let side = ((modules + quiet * 2) * scale) as u32;
        let colors = code.to_colors();
        let image = image::RgbaImage::from_fn(side, side, |x, y| {
            let mx = (x as usize / scale).checked_sub(quiet);
            let my = (y as usize / scale).checked_sub(quiet);
            let dark = matches!((mx, my), (Some(mx), Some(my)) if mx < modules && my < modules
                && colors[my * modules + mx] == qrcode::Color::Dark);
            image::Rgba(if dark {
                [0, 0, 0, 255]
            } else {
                [255, 255, 255, 255]
            })
        });
        let mut png = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(
            decode_qr(decoded.as_raw(), side, side).as_deref(),
            Some("https://rapidcap.app/qr")
        );
        let blank = vec![255u8; 64 * 64 * 4];
        assert_eq!(decode_qr(&blank, 64, 64), None);
    }
}
