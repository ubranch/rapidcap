//! Copy text: QR payload first, OCR otherwise, onto the clipboard.

use gpui::App;
use rapidcap_capture::{
    CapturedFrame, decode_qr, is_url, join_lines, recognize_text, write_clipboard_text_if,
};

use crate::i18n::t;
use crate::toast;

/// What Copy text put on the clipboard.
#[derive(Debug, Eq, PartialEq)]
pub enum Copied {
    Qr(String),
    Text {
        lines: usize,
    },
    Nothing,
    /// Someone copied something else while OCR ran; their copy is kept.
    Superseded,
}

/// Read the frame and copy the result. Runs off the UI thread: OCR blocks.
/// `since` is the clipboard sequence when the user asked; a newer copy wins.
pub fn copy_text(frame: &CapturedFrame, since: u32) -> Result<Copied, String> {
    if let Some(payload) = decode_qr(&frame.rgba, frame.width, frame.height) {
        let written =
            write_clipboard_text_if(&payload, since).map_err(|error| error.to_string())?;
        return Ok(if written {
            Copied::Qr(payload)
        } else {
            Copied::Superseded
        });
    }
    let text = join_lines(recognize_text(&frame.rgba, frame.width, frame.height)?);
    if text.trim().is_empty() {
        return Ok(Copied::Nothing);
    }
    if !write_clipboard_text_if(&text, since).map_err(|error| error.to_string())? {
        return Ok(Copied::Superseded);
    }
    Ok(Copied::Text {
        lines: text.lines().count(),
    })
}

/// Copy text from an image file (the preview's button).
pub fn copy_text_from_file(path: &std::path::Path, since: u32) -> Result<Copied, String> {
    let rgba = image::open(path)
        .map_err(|error| error.to_string())?
        .into_rgba8();
    let (width, height) = rgba.dimensions();
    copy_text(
        &CapturedFrame {
            rgba: rgba.into_raw(),
            width,
            height,
        },
        since,
    )
}

/// The toast for a finished Copy text.
pub fn announce(cx: &mut App, copied: &Copied) {
    let (title, url) = match copied {
        Copied::Qr(payload) => (
            t("QR copied").to_string(),
            is_url(payload).then(|| payload.trim().to_string()),
        ),
        Copied::Text { lines } => (
            t("Text copied ({n} lines)").replace("{n}", &lines.to_string()),
            None,
        ),
        Copied::Nothing => (t("No text found").to_string(), None),
        Copied::Superseded => return,
    };
    if let Err(error) = toast::show_message(cx, title, url) {
        tracing::warn!(%error, "open copy-text toast");
    }
}
