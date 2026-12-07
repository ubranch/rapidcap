//! Clipboard on Windows: CF_DIBV5 for the pixels, CF_HDROP and CF_UNICODETEXT
//! for the file, all published in one open/close of the clipboard.

use std::{
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use super::ClipboardError;
use crate::{PhysicalRegion, PixelGrid, SavedCapture};
use windows::{
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
                OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{CF_DIBV5, CF_HDROP, CF_UNICODETEXT},
        },
    },
    core::w,
};

/// A screenshot: the pixels *and* the file, so a paste lands as an image in
/// chat and as a file in a folder.
pub fn write_clipboard(capture: &SavedCapture) -> Result<(), ClipboardError> {
    let dib = dibv5_bytes(&capture.rgba, capture.width, capture.height)?;
    write_formats(&capture.path, Some(dib), None).map(drop)
}

/// A recording: the file only.
///
/// Video and GIF used to skip the clipboard entirely, so stopping a recording
/// left you with a path in a toast and nothing to paste. There is no `CF_DIBV5`
/// to offer here - a video has no single frame to be - but `CF_HDROP` is what
/// every file target actually reads, and it is what Explorer produces when you
/// copy a file. Paste into chat, into a mail draft, into a folder: all work.
pub fn write_clipboard_file(path: &Path) -> Result<(), ClipboardError> {
    write_formats(path, None, None).map(drop)
}

/// The pixels alone, before the file exists: a paste works the moment the
/// mouse is up, and encoding the PNG runs after. Returns the token this write
/// put on the clipboard in RapidCap's own format, for [`add_clipboard_file`].
pub fn write_clipboard_image(rgba: &[u8], width: u32, height: u32) -> Result<u64, ClipboardError> {
    let dib = dibv5_bytes(rgba, width, height)?;
    let marker = marker_format()?;
    let token = next_token();
    publish(
        vec![
            (CF_DIBV5.0 as u32, GlobalBlock::new(&dib)?),
            (marker, GlobalBlock::new(&token.to_le_bytes())?),
        ],
        None,
    )?;
    Ok(token)
}

/// [`write_clipboard_image`] straight from a BGRA grab: `region` (grab-local)
/// goes row by row into the clipboard block, which is already the DIB's
/// layout - no RGBA round trip and no intermediate buffer.
pub fn write_clipboard_bgra(
    grid: PixelGrid<'_>,
    region: &PhysicalRegion,
) -> Result<u64, ClipboardError> {
    let (x, y) = (region.x as usize, region.y as usize);
    let (width, height) = (region.width as usize, region.height as usize);
    let stride = grid.stride as usize;
    if region.x < 0
        || region.y < 0
        || width == 0
        || height == 0
        || x + width > grid.width as usize
        || y + height > grid.height as usize
        || grid.bytes.len() < stride * grid.height as usize
    {
        return Err(ClipboardError(
            "pixel buffer dimensions do not match".into(),
        ));
    }
    let row = width * 4;
    let header = dibv5_header(region.width, region.height);
    let dib = GlobalBlock::filled(header.len() + row * height, |block| {
        block[..header.len()].copy_from_slice(&header);
        // Bottom-up, as the header's positive height says.
        for (out, source_y) in block[header.len()..]
            .chunks_exact_mut(row)
            .zip((y..y + height).rev())
        {
            let start = source_y * stride + x * 4;
            out.copy_from_slice(&grid.bytes[start..start + row]);
        }
    })?;
    let marker = marker_format()?;
    let token = next_token();
    publish(
        vec![
            (CF_DIBV5.0 as u32, dib),
            (marker, GlobalBlock::new(&token.to_le_bytes())?),
        ],
        None,
    )?;
    Ok(token)
}

/// Republishes the pixels with the saved file once it lands, but only if the
/// clipboard still holds `token`: the user's newer copy wins. `Ok(false)`
/// means the clipboard had moved on and was left alone. The token is read
/// with the clipboard open, so no copy can land between the check and the
/// write - and unlike a sequence number read after the first write, a copy
/// made right after that write cannot be mistaken for ours.
///
/// The pixels are copied block to block from the clipboard itself: the token
/// matched, so the image there is the one the early write put down.
pub fn add_clipboard_file(capture: &SavedCapture, token: u64) -> Result<bool, ClipboardError> {
    write_formats(&capture.path, None, Some(token))
}

/// RapidCap's private format: an 8-byte token naming one early image write.
fn marker_format() -> Result<u32, ClipboardError> {
    let format = unsafe { RegisterClipboardFormatW(w!("RapidCap Capture Token")) };
    if format == 0 {
        return Err(ClipboardError(
            "register RapidCap token format failed".into(),
        ));
    }
    Ok(format)
}

/// Unique per write in this process, and time-seeded so another RapidCap
/// process does not repeat it.
fn next_token() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos() as u64)
        .unwrap_or_default();
    seed ^ (u64::from(std::process::id()) << 32) ^ NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The token on the open clipboard, if RapidCap's format is there.
fn clipboard_token(marker: u32) -> Option<u64> {
    let handle = unsafe { GetClipboardData(marker) }.ok()?;
    let block = HGLOBAL(handle.0);
    if unsafe { GlobalSize(block) } < 8 {
        return None;
    }
    let pointer = unsafe { GlobalLock(block) };
    if pointer.is_null() {
        return None;
    }
    let mut bytes = [0_u8; 8];
    // SAFETY: the block is at least 8 bytes, checked above, and locked.
    unsafe {
        std::ptr::copy_nonoverlapping(pointer.cast::<u8>(), bytes.as_mut_ptr(), 8);
        drop(GlobalUnlock(block));
    }
    Some(u64::from_le_bytes(bytes))
}

/// The clipboard's change counter: a different value later means someone
/// else copied in between.
pub fn clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Plain text, nothing else.
///
/// No `CF_HDROP` and no Preferred DropEffect: there is no file here, and a drop
/// effect on a text-only clipboard tells Explorer to expect one.
pub fn write_clipboard_text(text: &str) -> Result<(), ClipboardError> {
    publish(text_formats(text)?, None).map(drop)
}

/// Plain text, but only if the clipboard sequence is still `since` once the
/// clipboard is ours. `Ok(false)`: someone copied in between, left alone.
pub fn write_clipboard_text_if(text: &str, since: u32) -> Result<bool, ClipboardError> {
    publish_guarded(text_formats(text)?, None, Some(since), false)
}

fn text_formats(text: &str) -> Result<Vec<(u32, GlobalBlock)>, ClipboardError> {
    let bytes: Vec<u8> = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    Ok(vec![(CF_UNICODETEXT.0 as u32, GlobalBlock::new(&bytes)?)])
}

fn write_formats(
    path: &Path,
    dib: Option<Vec<u8>>,
    only_if: Option<u64>,
) -> Result<bool, ClipboardError> {
    let text = unicode_path_bytes(path);
    let drop = hdrop_bytes(path);
    let effect = 1_u32.to_le_bytes();
    // Registered before the clipboard is opened, because it can be: holding the
    // clipboard while asking the system for a format id keeps every other app
    // waiting for no reason.
    let drop_effect = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
    if drop_effect == 0 {
        return Err(ClipboardError(
            "register Preferred DropEffect failed".into(),
        ));
    }

    let mut formats = Vec::with_capacity(4);
    if let Some(dib) = &dib {
        formats.push((CF_DIBV5.0 as u32, GlobalBlock::new(dib)?));
    }
    formats.push((CF_UNICODETEXT.0 as u32, GlobalBlock::new(&text)?));
    formats.push((CF_HDROP.0 as u32, GlobalBlock::new(&drop)?));
    formats.push((drop_effect, GlobalBlock::new(&effect)?));
    publish_guarded(formats, only_if, None, only_if.is_some())
}

/// Takes the clipboard once and publishes every format on it.
///
/// The five attempts are not a retry policy for a flaky call: `OpenClipboard`
/// fails while another app holds the clipboard open, which is a normal thing
/// for an app to do for a few milliseconds after a copy.
///
/// With `only_if`, nothing is written unless the clipboard still holds that
/// RapidCap token once the clipboard is ours; `Ok(false)` reports that.
fn publish(formats: Vec<(u32, GlobalBlock)>, only_if: Option<u64>) -> Result<bool, ClipboardError> {
    publish_guarded(formats, only_if, None, false)
}

/// [`publish`], plus `only_if_sequence`: checked with the clipboard open, so
/// no copy can land between the check and `EmptyClipboard`. `keep_dib`
/// republishes the `CF_DIBV5` already on the clipboard.
fn publish_guarded(
    mut formats: Vec<(u32, GlobalBlock)>,
    only_if: Option<u64>,
    only_if_sequence: Option<u32>,
    keep_dib: bool,
) -> Result<bool, ClipboardError> {
    let marker = only_if.map(|_| marker_format()).transpose()?;
    let started = std::time::Instant::now();
    let mut opened = false;
    for _ in 0..5 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            opened = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if !opened {
        return Err(ClipboardError("clipboard is busy".into()));
    }
    let _close = ClipboardGuard;
    if let (Some(token), Some(marker)) = (only_if, marker)
        && clipboard_token(marker) != Some(token)
    {
        return Ok(false);
    }
    if only_if_sequence.is_some_and(|since| clipboard_sequence() != since) {
        return Ok(false);
    }
    if keep_dib {
        let dib = clipboard_block(CF_DIBV5.0 as u32)
            .ok_or_else(|| ClipboardError("the clipboard image is gone".into()))??;
        formats.insert(0, (CF_DIBV5.0 as u32, dib));
    }
    let open = started.elapsed();
    unsafe { EmptyClipboard() }.map_err(win_error)?;

    for (format, block) in formats.iter_mut() {
        let handle = block.handle();
        unsafe { SetClipboardData(*format, Some(HANDLE(handle.0))) }.map_err(win_error)?;
        block.transfer();
    }
    tracing::info!(
        formats = formats.len(),
        open_ms = open.as_secs_f64() * 1000.0,
        empty_set_ms = (started.elapsed() - open).as_secs_f64() * 1000.0,
        "clipboard publish timings"
    );
    Ok(true)
}

/// A copy of `format`'s block on the open clipboard, `None` if absent.
fn clipboard_block(format: u32) -> Option<Result<GlobalBlock, ClipboardError>> {
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    let block = HGLOBAL(handle.0);
    let size = unsafe { GlobalSize(block) };
    let pointer = unsafe { GlobalLock(block) };
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the block is locked and `size` bytes long.
    let copy = GlobalBlock::new(unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), size) });
    unsafe { drop(GlobalUnlock(block)) };
    Some(copy)
}

/// BITMAPV5HEADER for a bottom-up 32-bit BGRA image with alpha, sRGB.
fn dibv5_header(width: u32, height: u32) -> [u8; 124] {
    let mut bytes = [0_u8; 124];
    bytes[0..4].copy_from_slice(&124_u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&(width as i32).to_le_bytes());
    bytes[8..12].copy_from_slice(&(height as i32).to_le_bytes());
    bytes[12..14].copy_from_slice(&1_u16.to_le_bytes());
    bytes[14..16].copy_from_slice(&32_u16.to_le_bytes());
    bytes[16..20].copy_from_slice(&3_u32.to_le_bytes());
    bytes[20..24].copy_from_slice(&(width * height * 4).to_le_bytes());
    bytes[40..44].copy_from_slice(&0x00ff_0000_u32.to_le_bytes());
    bytes[44..48].copy_from_slice(&0x0000_ff00_u32.to_le_bytes());
    bytes[48..52].copy_from_slice(&0x0000_00ff_u32.to_le_bytes());
    bytes[52..56].copy_from_slice(&0xff00_0000_u32.to_le_bytes());
    bytes[56..60].copy_from_slice(&0x7352_4742_u32.to_le_bytes());
    bytes
}

fn dibv5_bytes(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, ClipboardError> {
    let expected = width as usize * height as usize * 4;
    if width == 0 || height == 0 || rgba.len() != expected {
        return Err(ClipboardError(
            "pixel buffer dimensions do not match".into(),
        ));
    }
    // Header plus every pixel, reserved up front. `extend` below feeds this from
    // a `flat_map`, which reports no upper size hint, so the buffer used to grow
    // by doubling and recopy the whole image several times over.
    let mut bytes = Vec::with_capacity(124 + expected);
    bytes.extend_from_slice(&dibv5_header(width, height));
    for row in rgba.chunks_exact(width as usize * 4).rev() {
        for pixel in row.as_chunks::<4>().0 {
            bytes.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
    }
    Ok(bytes)
}

fn unicode_path_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str()
        .encode_wide()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn hdrop_bytes(path: &Path) -> Vec<u8> {
    let mut bytes = vec![0; 20];
    bytes[0..4].copy_from_slice(&20_u32.to_le_bytes());
    bytes[16..20].copy_from_slice(&1_u32.to_le_bytes());
    bytes.extend(unicode_path_bytes(path));
    bytes.extend([0, 0]);
    bytes
}

struct GlobalBlock(Option<HGLOBAL>);

impl GlobalBlock {
    fn new(bytes: &[u8]) -> Result<Self, ClipboardError> {
        Self::filled(bytes.len(), |block| block.copy_from_slice(bytes))
    }

    /// A `len`-byte block, written in place by `fill`.
    fn filled(len: usize, fill: impl FnOnce(&mut [u8])) -> Result<Self, ClipboardError> {
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, len) }.map_err(win_error)?;
        let pointer = unsafe { GlobalLock(handle) };
        if pointer.is_null() {
            unsafe { drop(GlobalFree(Some(handle))) };
            return Err(ClipboardError("GlobalLock failed".into()));
        }
        // SAFETY: the block is locked and at least `len` bytes long.
        fill(unsafe { std::slice::from_raw_parts_mut(pointer.cast::<u8>(), len) });
        unsafe { drop(GlobalUnlock(handle)) };
        Ok(Self(Some(handle)))
    }

    fn handle(&self) -> HGLOBAL {
        self.0.expect("clipboard block already transferred")
    }

    fn transfer(&mut self) {
        self.0 = None;
    }
}

impl Drop for GlobalBlock {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            unsafe { drop(GlobalFree(Some(handle))) };
        }
    }
}

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe { drop(CloseClipboard()) };
    }
}

fn win_error(error: windows::core::Error) -> ClipboardError {
    ClipboardError(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dibv5_is_bottom_up_bgra() {
        let rgba = [1, 2, 3, 4, 5, 6, 7, 8];
        let bytes = dibv5_bytes(&rgba, 1, 2).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[0..4].try_into().unwrap()), 124);
        assert_eq!(i32::from_le_bytes(bytes[8..12].try_into().unwrap()), 2);
        assert_eq!(&bytes[124..128], &[7, 6, 5, 8]);
    }

    /// The direct BGRA path lays out the same block as the RGBA one.
    #[test]
    fn bgra_block_matches_rgba_dib() {
        // 3 x 2 BGRA, stride 16 (one pad pixel); crop the right 2 x 2.
        let bgra: Vec<u8> = (0..32).collect();
        let grid = PixelGrid {
            bytes: &bgra,
            width: 3,
            height: 2,
            stride: 16,
        };
        let region = PhysicalRegion {
            x: 1,
            y: 0,
            width: 2,
            height: 2,
        };
        let rgba = grid.crop_rgba(region.clone()).unwrap();
        let expected = dibv5_bytes(&rgba.rgba, 2, 2).unwrap();
        let mut got = Vec::new();
        let header = dibv5_header(2, 2);
        got.extend_from_slice(&header);
        for source_y in (0..2).rev() {
            let start = source_y * 16 + 4;
            got.extend_from_slice(&bgra[start..start + 8]);
        }
        assert_eq!(got, expected);
    }

    #[test]
    fn file_drop_is_wide_and_double_terminated() {
        let bytes = hdrop_bytes(Path::new(r"C:\Shots\one.png"));
        assert_eq!(u32::from_le_bytes(bytes[0..4].try_into().unwrap()), 20);
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 1);
        assert!(bytes.ends_with(&[0, 0, 0, 0]));
    }

    /// Crop, clipboard bytes and PNG encode of a 2560x1440 grab, the work
    /// between mouse-up and the saved file. Run with
    /// `cargo test -p rapidcap-capture --release -- --ignored --nocapture screenshot_pipeline`.
    #[test]
    #[ignore = "benchmark; over 2 s in a debug build"]
    fn screenshot_pipeline_timings() {
        use crate::{CaptureTarget, FrozenScreen, PhysicalRegion, RawFrame};
        use std::time::Instant;

        let (width, height) = (2560_u32, 1440_u32);
        // Flat UI panels with a band of noisy "text" rows: a desktop, not
        // white noise, so the PNG size means something.
        let mut seed = 1_u32;
        let mut bytes = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                let panel = ((x / 320 + y / 180) % 4) as u8 * 50;
                let noisy = y % 24 < 12 && x % 640 < 400;
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let ink = if noisy && seed >> 29 == 0 { 0 } else { panel };
                bytes.extend_from_slice(&[ink, ink.wrapping_add(20), 200, 255]);
            }
        }
        let bounds = PhysicalRegion {
            x: 0,
            y: 0,
            width,
            height,
        };
        let screen = FrozenScreen::new(
            bounds.clone(),
            RawFrame {
                bytes,
                width,
                height,
                stride: width * 4,
            },
        );
        let dir = std::env::temp_dir().join("rapidcap-bench");
        std::fs::create_dir_all(&dir).unwrap();

        let started = Instant::now();
        let crop = screen.crop(&CaptureTarget::Region(bounds)).unwrap();
        let cropped = started.elapsed();
        let dib = dibv5_bytes(&crop.rgba, crop.width, crop.height).unwrap();
        let clipboard = started.elapsed() - cropped;
        let path = crate::save_screenshot(
            &crop.rgba,
            crop.width,
            crop.height,
            &dir.join("bench"),
            usize::MAX,
            90,
        )
        .unwrap();
        let saved = started.elapsed() - cropped - clipboard;
        let size = std::fs::metadata(&path).unwrap().len();
        eprintln!(
            "crop {cropped:?} | dib {clipboard:?} ({} B) | png encode+write {saved:?} ({size} B)",
            dib.len()
        );
    }
}
