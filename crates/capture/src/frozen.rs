//! The still picture of the desktop the selection overlay shows, and the
//! pixels a screenshot is then cut from, so what the user framed is exactly
//! what gets saved.
//!
//! A GDI `BitBlt` of the whole virtual screen rather than Windows Graphics
//! Capture: one call covers every monitor, it does not wait for DWM to push a
//! frame, and it costs tens of milliseconds where WGC costs a session start
//! per monitor. The overlay is not open yet when it runs, so it cannot be in
//! the picture.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::{CaptureTarget, CapturedFrame, PhysicalRegion, PixelGrid, RawFrame};

/// One grab of the virtual screen, BGRA with opaque alpha, tightly packed.
pub struct FrozenScreen {
    /// Where the pixels sit in virtual-screen coordinates.
    pub bounds: PhysicalRegion,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// Shared, so the overlay's texture and this grab are one buffer.
    pixels: Arc<dyn AsRef<[u8]> + Send + Sync>,
}

impl FrozenScreen {
    pub fn new(bounds: PhysicalRegion, frame: RawFrame) -> Self {
        Self::shared(
            bounds,
            frame.width,
            frame.height,
            frame.stride,
            Arc::new(frame.bytes),
        )
    }

    /// Pixels owned elsewhere - the desktop passes its GPUI image.
    pub fn shared(
        bounds: PhysicalRegion,
        width: u32,
        height: u32,
        stride: u32,
        pixels: Arc<dyn AsRef<[u8]> + Send + Sync>,
    ) -> Self {
        Self {
            bounds,
            width,
            height,
            stride,
            pixels,
        }
    }

    pub fn grid(&self) -> PixelGrid<'_> {
        PixelGrid {
            bytes: (*self.pixels).as_ref(),
            width: self.width,
            height: self.height,
            stride: self.stride,
        }
    }

    /// BGRA of the pixel at a virtual-screen point, `None` off the grab.
    pub fn pixel(&self, x: i32, y: i32) -> Option<[u8; 4]> {
        let local_x = x.checked_sub(self.bounds.x)?;
        let local_y = y.checked_sub(self.bounds.y)?;
        if local_x < 0
            || local_y < 0
            || local_x as u32 >= self.width
            || local_y as u32 >= self.height
        {
            return None;
        }
        let start = local_y as usize * self.stride as usize + local_x as usize * 4;
        let bytes = self.grid().bytes.get(start..start + 4)?;
        Some([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    /// `#RRGGBB` of the pixel at a virtual-screen point: the colour the
    /// saved file holds there, since the shot is cropped from this grab.
    pub fn hex_at(&self, x: i32, y: i32) -> Option<String> {
        let [b, g, r, _] = self.pixel(x, y)?;
        Some(format!("#{r:02X}{g:02X}{b:02X}"))
    }

    /// The target clipped to the grab, in grab-local pixels.
    pub fn local(&self, target: &CaptureTarget) -> Option<PhysicalRegion> {
        let region = match target {
            CaptureTarget::Region(region) | CaptureTarget::Window { region, .. } => region,
        };
        let visible = region.intersection(self.bounds.clone())?;
        Some(PhysicalRegion {
            x: visible.x - self.bounds.x,
            y: visible.y - self.bounds.y,
            width: visible.width,
            height: visible.height,
        })
    }

    /// The target cut out of this grab as RGBA, clipped to the grab.
    pub fn crop(&self, target: &CaptureTarget) -> Option<CapturedFrame> {
        self.grid().crop_rgba(self.local(target)?)
    }
}

/// A grab older than this is never used for a capture. The overlay is gone by
/// then, so the user is no longer looking at that picture.
const STALE_AFTER: Duration = Duration::from_secs(120);

static PENDING: Mutex<Option<(Instant, Arc<FrozenScreen>)>> = Mutex::new(None);

fn pending() -> MutexGuard<'static, Option<(Instant, Arc<FrozenScreen>)>> {
    PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Make `screen` the source of the next screenshot.
pub fn hold_frozen(screen: Arc<FrozenScreen>) {
    *pending() = Some((Instant::now(), screen));
}

/// Forget the held grab: the selection was cancelled.
pub fn release_frozen() {
    *pending() = None;
}

/// The held grab and `target` clipped to it in grab-local pixels, once.
/// `None` when nothing is held, the grab is stale, or the target lies outside
/// it - the caller then captures live.
pub fn take_frozen(target: &CaptureTarget) -> Option<(Arc<FrozenScreen>, PhysicalRegion)> {
    let (taken_at, screen) = pending().take()?;
    if taken_at.elapsed() > STALE_AFTER {
        return None;
    }
    let local = screen.local(target)?;
    Some((screen, local))
}

/// [`take_frozen`], cut to RGBA.
pub fn take_frozen_crop(target: &CaptureTarget) -> Option<CapturedFrame> {
    let (screen, local) = take_frozen(target)?;
    screen.grid().crop_rgba(local)
}

/// Which path the last [`freeze_screen`] on this thread took: `dxgi` or `gdi`.
#[cfg(windows)]
pub fn last_grab_path() -> &'static str {
    LAST_PATH.with(|p| p.get())
}

#[cfg(windows)]
thread_local! {
    static LAST_PATH: std::cell::Cell<&'static str> = const { std::cell::Cell::new("gdi") };
}

/// Copy `bounds` of the desktop, in physical pixels: Desktop Duplication
/// first, GDI `BitBlt` on any failure. `RAPIDCAP_GRAB=gdi` forces GDI.
///
/// `hid_windows`: RapidCap hid windows just before; the grab must not
/// predate that (see `dxgi_grab`).
#[cfg(windows)]
pub fn freeze_screen(
    bounds: &PhysicalRegion,
    hid_windows: bool,
) -> Result<crate::RawFrame, crate::CaptureError> {
    static LOGGED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    if std::env::var("RAPIDCAP_GRAB").as_deref() != Ok("gdi") {
        match crate::dxgi_grab::grab(bounds, hid_windows) {
            Ok(frame) => {
                LAST_PATH.with(|p| p.set("dxgi"));
                return Ok(frame);
            }
            Err(reason) => {
                let mut logged = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
                if !logged.contains(&reason) {
                    logged.push(reason);
                    tracing::info!(reason, "dxgi grab fell back to gdi");
                }
            }
        }
    }
    LAST_PATH.with(|p| p.set("gdi"));
    gdi::freeze_screen(bounds)
}

#[cfg(windows)]
mod gdi {
    use std::{ffi::c_void, mem::size_of, ptr::null_mut};

    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
        CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HGDIOBJ,
        ReleaseDC, SRCCOPY, SelectObject,
    };

    use crate::{CaptureError, PhysicalRegion, RawFrame, geometry::capture_error};

    /// Copy `bounds` of the desktop, in physical pixels.
    ///
    /// The process is per-monitor DPI aware, so the screen DC is not scaled and
    /// `bounds` - from `GetSystemMetrics(SM_*VIRTUALSCREEN)` - maps 1:1.
    pub fn freeze_screen(bounds: &PhysicalRegion) -> Result<RawFrame, CaptureError> {
        let width = bounds.width as i32;
        let height = bounds.height as i32;
        if width <= 0 || height <= 0 {
            return Err(CaptureError("the virtual screen is empty".into()));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative: top-down rows, the order `RawFrame` uses.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: every handle made here is released on every path below, the
        // DIB's memory is only read after `GdiFlush` while the bitmap is alive,
        // and the read is exactly width * height * 4 bytes - the size GDI
        // allocated for a 32-bit top-down DIB of these dimensions.
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err(CaptureError("no screen device context".into()));
            }
            let memory = CreateCompatibleDC(Some(screen));
            let mut bits: *mut c_void = null_mut();
            let bitmap =
                match CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                    Ok(bitmap) if !bits.is_null() => bitmap,
                    Ok(bitmap) => {
                        let _ = DeleteObject(HGDIOBJ(bitmap.0));
                        let _ = DeleteDC(memory);
                        ReleaseDC(None, screen);
                        return Err(CaptureError("screen bitmap has no pixels".into()));
                    }
                    Err(error) => {
                        let _ = DeleteDC(memory);
                        ReleaseDC(None, screen);
                        return Err(capture_error(error));
                    }
                };
            let previous = SelectObject(memory, HGDIOBJ(bitmap.0));
            let copied = BitBlt(
                memory,
                0,
                0,
                width,
                height,
                Some(screen),
                bounds.x,
                bounds.y,
                SRCCOPY | CAPTUREBLT,
            );
            let _ = GdiFlush();
            let len = width as usize * height as usize * 4;
            let mut bytes = Vec::new();
            if copied.is_ok() {
                // One pass out of the DIB. GDI leaves the alpha byte at zero;
                // the overlay draws this as an image, and a saved PNG would
                // come out transparent.
                let source = std::slice::from_raw_parts(bits as *const u8, len);
                bytes = vec![0; len];
                for (out, pixel) in bytes
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(source.as_chunks::<4>().0)
                {
                    *out = [pixel[0], pixel[1], pixel[2], 255];
                }
            }
            SelectObject(memory, previous);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);
            copied.map_err(capture_error)?;
            Ok(RawFrame {
                bytes,
                width: width as u32,
                height: height as u32,
                stride: width as u32 * 4,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> FrozenScreen {
        // 2 x 2 at (-2, 10); BGRA, pixel n has blue = n.
        FrozenScreen::new(
            PhysicalRegion {
                x: -2,
                y: 10,
                width: 2,
                height: 2,
            },
            RawFrame {
                bytes: vec![0, 0, 9, 255, 1, 0, 9, 255, 2, 0, 9, 255, 3, 0, 9, 255],
                width: 2,
                height: 2,
                stride: 8,
            },
        )
    }

    #[test]
    fn pixel_reads_in_virtual_screen_coordinates() {
        let screen = screen();
        assert_eq!(screen.pixel(-2, 10), Some([0, 0, 9, 255]));
        assert_eq!(screen.pixel(-1, 11), Some([3, 0, 9, 255]));
        assert_eq!(screen.pixel(0, 10), None);
        assert_eq!(screen.pixel(-3, 10), None);
    }

    /// The loupe's hex is the pixel the saved PNG holds at that point.
    #[test]
    fn hex_matches_the_pixel_in_the_saved_crop() {
        let screen = screen();
        let crop = screen
            .crop(&CaptureTarget::Region(PhysicalRegion {
                x: -2,
                y: 10,
                width: 2,
                height: 2,
            }))
            .unwrap();
        for (index, (x, y)) in [(-2, 10), (-1, 10), (-2, 11), (-1, 11)]
            .into_iter()
            .enumerate()
        {
            let rgba = &crop.rgba[index * 4..index * 4 + 3];
            let expected = format!("#{:02X}{:02X}{:02X}", rgba[0], rgba[1], rgba[2]);
            assert_eq!(screen.hex_at(x, y), Some(expected));
        }
        assert_eq!(screen.hex_at(-2, 10).as_deref(), Some("#090000"));
        assert_eq!(screen.hex_at(0, 10), None);
    }

    #[test]
    fn crop_clips_to_the_grab_and_turns_rgba() {
        let crop = screen()
            .crop(&CaptureTarget::Region(PhysicalRegion {
                x: -5,
                y: 0,
                width: 50,
                height: 50,
            }))
            .unwrap();
        assert_eq!((crop.width, crop.height), (2, 2));
        assert_eq!(&crop.rgba[..4], &[9, 0, 0, 255]);
    }

    #[test]
    fn a_held_grab_is_used_once() {
        hold_frozen(Arc::new(screen()));
        let target = CaptureTarget::Region(screen().bounds);
        assert!(take_frozen_crop(&target).is_some());
        assert!(take_frozen_crop(&target).is_none());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires an interactive Windows desktop"]
    fn freezing_the_desktop_is_fast() {
        let bounds = PhysicalRegion {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let started = Instant::now();
        let frame = freeze_screen(&bounds, false).unwrap();
        eprintln!("freeze took {:?}", started.elapsed());
        assert_eq!(frame.bytes.len(), 1920 * 1080 * 4);
    }
}
