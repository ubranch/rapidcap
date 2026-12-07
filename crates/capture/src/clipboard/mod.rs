//! Putting a capture on the system clipboard.
//!
//! The error type lives here so both backends report failures the same way; the
//! two `write_clipboard*` entry points come from whichever platform module is
//! compiled in.

use std::fmt;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub use macos::{write_clipboard, write_clipboard_file, write_clipboard_text};
#[cfg(windows)]
pub use windows::{
    add_clipboard_file, clipboard_sequence, write_clipboard, write_clipboard_bgra,
    write_clipboard_file, write_clipboard_image, write_clipboard_text, write_clipboard_text_if,
};

/// macOS keeps the one write after the save: no early image-only write, so
/// the later full write always goes ahead.
#[cfg(target_os = "macos")]
pub fn write_clipboard_image(
    _rgba: &[u8],
    _width: u32,
    _height: u32,
) -> Result<u64, ClipboardError> {
    Ok(0)
}

#[cfg(target_os = "macos")]
pub fn write_clipboard_bgra(
    _grid: crate::PixelGrid<'_>,
    _region: &crate::PhysicalRegion,
) -> Result<u64, ClipboardError> {
    Ok(0)
}

#[cfg(target_os = "macos")]
pub fn add_clipboard_file(
    capture: &crate::SavedCapture,
    _token: u64,
) -> Result<bool, ClipboardError> {
    write_clipboard(capture).map(|()| true)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClipboardError(pub(crate) String);

impl fmt::Display for ClipboardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ClipboardError {}
