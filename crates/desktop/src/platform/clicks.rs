//! "Show clicks": a short accent ring at each mouse press while recording.
//!
//! A `WH_MOUSE_LL` hook on its own thread sees every press system-wide. The
//! same thread owns one small layered, click-through, topmost window that it
//! moves to the press and fades out over [`RING_LIFETIME`]. The window is not
//! excluded from capture, so `ddagrab` records it into the take.

use std::{
    cell::RefCell,
    sync::Mutex,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM},
        Graphics::Gdi::{
            AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
            CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
            MONITOR_DEFAULTTONEAREST, MonitorFromPoint, ReleaseDC, SelectObject,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::{
                CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                GetMessageW, HWND_TOPMOST, KillTimer, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
                PeekMessageW, PostMessageW, PostThreadMessageW, RegisterClassW, SW_HIDE,
                SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetTimer, SetWindowPos,
                SetWindowsHookExW, ShowWindow, ULW_ALPHA, UnhookWindowsHookEx, UpdateLayeredWindow,
                WH_MOUSE_LL, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN, WM_TIMER,
                WM_XBUTTONDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
    },
    core::w,
};

/// How long one ring takes to grow and fade away.
const RING_LIFETIME: Duration = Duration::from_millis(350);
/// Ring window side and stroke in logical pixels, scaled by the monitor's DPI.
const RING_LOGICAL: f32 = 44.0;
const STROKE_LOGICAL: f32 = 3.0;
/// Repaint interval while a ring fades.
const FRAME_MS: u32 = 16;
/// Posted by the hook to the ring window: a press at (wParam, lParam).
const WM_CLICK: u32 = 0x8000 + 0x43; // WM_APP + 'C'

/// What the UI asked for, and the hook thread serving it.
struct Hook {
    /// The latest `set_click_rings` value.
    wanted: bool,
    /// A hook thread is starting and has not reported yet.
    starting: bool,
    /// The running hook thread's id.
    thread: Option<u32>,
}

static HOOK: Mutex<Hook> = Mutex::new(Hook {
    wanted: false,
    starting: false,
    thread: None,
});

fn hook_state() -> std::sync::MutexGuard<'static, Hook> {
    HOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Install (`on`) or remove the hook. Idempotent, and never waits: the hook
/// thread starts on its own, and a stop that arrives before it has finished
/// starting is picked up by the thread itself once it is ready.
pub fn set_click_rings(on: bool) {
    let mut hook = hook_state();
    hook.wanted = on;
    if on {
        if hook.thread.is_none() && !hook.starting {
            let colour = super::windows::frame_colour();
            match std::thread::Builder::new()
                .name("click-rings".into())
                .spawn(move || run(colour))
            {
                Ok(_) => hook.starting = true,
                Err(error) => tracing::error!(%error, "start click rings"),
            }
        }
    } else if let Some(id) = hook.thread.take() {
        // SAFETY: posting to a thread id we own; a dead thread just fails.
        let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

/// Called by a hook thread once it is ready: whether to keep running. A
/// stop that came in while it started makes it quit straight away.
fn report_ready(id: Option<u32>) -> bool {
    let mut hook = hook_state();
    hook.starting = false;
    match id {
        Some(id) if hook.wanted => {
            hook.thread = Some(id);
            true
        }
        _ => false,
    }
}

struct Ring {
    window: HWND,
    colour: u32,
    /// Press point, ring side and stroke in physical pixels.
    at: POINT,
    side: i32,
    stroke: f32,
    started: Option<Instant>,
}

thread_local! {
    static RING: RefCell<Option<Ring>> = const { RefCell::new(None) };
}

/// Hook thread body. Reports its thread id once the hook is in, or `None`
/// when it could not be installed.
fn run(colour: u32) {
    // SAFETY: plain Win32 calls on this thread's own window, hook and queue.
    unsafe {
        let mut msg = MSG::default();
        // Create the queue before anyone can post WM_QUIT to it.
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let Some(window) = ring_window() else {
            report_ready(None);
            return;
        };
        let instance = GetModuleHandleW(None)
            .ok()
            .map(|module| HINSTANCE(module.0));
        let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), instance, 0) {
            Ok(hook) => hook,
            Err(error) => {
                tracing::error!(%error, "install WH_MOUSE_LL");
                let _ = DestroyWindow(window);
                report_ready(None);
                return;
            }
        };
        RING.with_borrow_mut(|ring| {
            *ring = Some(Ring {
                window,
                colour,
                at: POINT::default(),
                side: 0,
                stroke: 0.0,
                started: None,
            })
        });
        if report_ready(Some(GetCurrentThreadId())) {
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
        }
        let _ = UnhookWindowsHookEx(hook);
        RING.with_borrow_mut(|ring| *ring = None);
        let _ = DestroyWindow(window);
    }
}

unsafe fn ring_window() -> Option<HWND> {
    unsafe extern "system" fn proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if message == WM_TIMER {
            step();
            return LRESULT(0);
        }
        if message == WM_CLICK {
            start(POINT {
                x: w.0 as i32,
                y: l.0 as i32,
            });
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(window, message, w, l) }
    }
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None).ok()?.0);
        let class = w!("RapidCapClickRing");
        // A second registration fails harmlessly; creation must succeed.
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        });
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            class,
            w!("RapidCap click"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
        .ok()
    }
}

unsafe extern "system" fn hook_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    let press = matches!(
        w.0 as u32,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
    );
    if code >= 0 && press {
        // SAFETY: for WH_MOUSE_LL, lParam points at an MSLLHOOKSTRUCT.
        let at = unsafe { (*(l.0 as *const MSLLHOOKSTRUCT)).pt };
        // Only post the point: drawing here would hold up every mouse click
        // on the system until the ring is painted.
        let window = RING.with(|ring| {
            ring.try_borrow()
                .ok()
                .and_then(|ring| ring.as_ref().map(|ring| ring.window))
        });
        if let Some(window) = window {
            // SAFETY: our own window on this thread; coordinates fit WPARAM/LPARAM.
            let _ = unsafe {
                PostMessageW(
                    Some(window),
                    WM_CLICK,
                    WPARAM(at.x as isize as usize),
                    LPARAM(at.y as isize),
                )
            };
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

fn start(at: POINT) {
    RING.with_borrow_mut(|ring| {
        let Some(ring) = ring else { return };
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        // SAFETY: plain queries and a timer on our own window.
        unsafe {
            let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            let scale = dpi_x as f32 / 96.0;
            ring.at = at;
            ring.side = (RING_LOGICAL * scale).round() as i32;
            ring.stroke = STROKE_LOGICAL * scale;
            ring.started = Some(Instant::now());
            SetTimer(Some(ring.window), 1, FRAME_MS, None);
        }
    });
    step();
}

/// Paint the ring for the time elapsed, or hide it once it has faded.
fn step() {
    RING.with_borrow_mut(|ring| {
        let Some(ring) = ring else { return };
        let Some(started) = ring.started else { return };
        let t = started.elapsed().as_secs_f32() / RING_LIFETIME.as_secs_f32();
        // SAFETY: our own window, timer and GDI objects.
        unsafe {
            if t >= 1.0 {
                let _ = KillTimer(Some(ring.window), 1);
                let _ = ShowWindow(ring.window, SW_HIDE);
                ring.started = None;
                return;
            }
            let pixels = ring_pixels(ring.side as u32, ring.stroke, t, ring.colour);
            paint(ring.window, ring.at, ring.side, &pixels);
        }
    });
}

unsafe fn paint(window: HWND, at: POINT, side: i32, pixels: &[u8]) {
    unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: side,
                biHeight: -side,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        if let Ok(bitmap) =
            CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0)
        {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len());
            let old = SelectObject(memory, bitmap.into());
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let origin = POINT {
                x: at.x - side / 2,
                y: at.y - side / 2,
            };
            let _ = UpdateLayeredWindow(
                window,
                Some(screen),
                Some(&origin),
                Some(&SIZE { cx: side, cy: side }),
                Some(memory),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(memory, old);
            let _ = DeleteObject(bitmap.into());
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            let _ = SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        }
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
    }
}

/// Premultiplied BGRA of a ring `t` (0..1) through its life: the radius grows
/// from 40% to 90% of the half side while the alpha falls from 1 to 0.
/// `colour` is GDI `0x00bbggrr`.
fn ring_pixels(side: u32, stroke: f32, t: f32, colour: u32) -> Vec<u8> {
    let t = t.clamp(0.0, 1.0);
    let half = side as f32 / 2.0;
    let radius = (half - stroke) * (0.4 + 0.5 * t);
    let fade = 1.0 - t;
    let (r, g, b) = (
        (colour & 0xff) as f32,
        ((colour >> 8) & 0xff) as f32,
        ((colour >> 16) & 0xff) as f32,
    );
    let mut pixels = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let dx = x as f32 + 0.5 - half;
            let dy = y as f32 + 0.5 - half;
            let off = ((dx * dx + dy * dy).sqrt() - radius).abs();
            // One pixel of antialiasing on each side of the stroke.
            let cover = (stroke / 2.0 + 0.5 - off).clamp(0.0, 1.0);
            let alpha = cover * fade;
            pixels.extend_from_slice(&[
                (b * alpha).round() as u8,
                (g * alpha).round() as u8,
                (r * alpha).round() as u8,
                (255.0 * alpha).round() as u8,
            ]);
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(pixels: &[u8], side: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * side + x) * 4) as usize;
        pixels[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn ring_is_a_hollow_accent_circle_at_the_start() {
        let side = 44;
        let pixels = ring_pixels(side, 3.0, 0.0, 0x00ff_8000);
        assert_eq!(pixels.len(), (side * side * 4) as usize);
        // Centre empty, a pixel on the radius opaque accent (B=ff, G=80, R=0).
        assert_eq!(at(&pixels, side, 22, 22), [0, 0, 0, 0]);
        let radius = ((22.0 - 3.0) * 0.4) as u32;
        assert_eq!(at(&pixels, side, 22 + radius, 22), [255, 128, 0, 255]);
        // Corners stay clear.
        assert_eq!(at(&pixels, side, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn ring_fades_out_and_stays_premultiplied() {
        let half_way = ring_pixels(44, 3.0, 0.5, 0x00ff_ffff);
        let peak = half_way.chunks(4).map(|px| px[3]).max().unwrap();
        assert!((120..=135).contains(&peak), "{peak}");
        assert!(
            half_way
                .chunks(4)
                .all(|px| px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3])
        );
        assert!(
            ring_pixels(44, 3.0, 1.0, 0x00ff_ffff)
                .iter()
                .all(|&byte| byte == 0)
        );
    }
}
