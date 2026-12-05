//! Window manipulation on Windows, via Win32.
//!
//! GPUI exposes none of this on Windows - no owner-draw always-on-top layer, no
//! drag-by-client-area, no size lock - so the panel, the overlay and the
//! recording frame are all driven by their HWNDs directly.

use std::{
    mem::size_of,
    os::windows::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::OnceLock,
    thread,
    time::Duration,
};

use anyhow::Context as _;
use gpui::DisplayId;
use rapidcap_capture::{CaptureTarget, LastRegion, PhysicalRegion};
use windows::{
    Win32::{
        Foundation::{
            COLORREF, CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE,
            HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
        },
        Graphics::{
            Dwm::{
                DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
                DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
                DwmGetWindowAttribute, DwmSetWindowAttribute,
            },
            Gdi::{
                CombineRgn, CreateRoundRectRgn, CreateSolidBrush, DeleteObject,
                EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
                MONITORINFO, MONITORINFOEXW, MonitorFromPoint, MonitorFromWindow, RGN_DIFF,
                SetWindowRgn,
            },
        },
        System::Com::IDataObject,
        System::LibraryLoader::GetModuleHandleW,
        System::Ole::{DROPEFFECT_COPY, OleInitialize, OleUninitialize},
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
        },
        System::Threading::{
            CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, OpenProcess,
            PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            SetEvent, WaitForSingleObject,
        },
        UI::{
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            Shell::{
                BHID_DataObject, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
                FOF_SILENT, FOF_WANTNUKEWARNING, IShellItem, SHCreateItemFromParsingName,
                SHDoDragDrop, SHFILEOPSTRUCTW, SHFileOperationW, ShellExecuteW,
            },
            WindowsAndMessaging::{
                ASFW_ANY, AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, FindWindowW,
                GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetCursorPos, GetSystemMetrics,
                GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HWND_NOTOPMOST,
                HWND_TOPMOST, LWA_ALPHA, RegisterClassW, SM_CXSMICON, SM_CXVIRTUALSCREEN,
                SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_RESTORE,
                SW_SHOW, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SWP_FRAMECHANGED, SWP_NOACTIVATE,
                SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow,
                SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowLongPtrW,
                SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WNDCLASSW, WS_CAPTION,
                WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_EX_TRANSPARENT, WS_MAXIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
            },
        },
    },
    core::{BOOL, PCWSTR, PWSTR, w},
};

fn window_rect(hwnd: HWND) -> anyhow::Result<RECT> {
    let mut rect = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .context("read foreground window bounds")?;
    Ok(rect)
}

fn capture_target_for_hwnd(hwnd: HWND) -> anyhow::Result<CaptureTarget> {
    let rect = window_rect(hwnd)?;
    let mut process_id = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut process_id)) };
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }
        .context("open foreground process")?;
    let process_name = process_name(process);
    unsafe { CloseHandle(process) }.context("close foreground process")?;

    Ok(CaptureTarget::Window {
        hwnd: hwnd.0 as isize,
        region: PhysicalRegion {
            x: rect.left,
            y: rect.top,
            width: (rect.right - rect.left) as u32,
            height: (rect.bottom - rect.top) as u32,
        },
        process_name: process_name?,
    })
}

fn process_name(process: HANDLE) -> anyhow::Result<String> {
    let mut buffer = vec![0_u16; 32_768];
    let mut length = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &raw mut length,
        )
    }
    .context("read foreground process name")?;
    Ok(
        PathBuf::from(String::from_utf16(&buffer[..length as usize])?)
            .file_stem()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow::anyhow!("foreground process has no file name"))?
            .to_owned(),
    )
}

pub struct SingleInstance(HANDLE);

/// Signalled by a second launch; the running instance shows its panel.
const SHOW_EVENT: PCWSTR = w!("Local\\com.inspire.rapidcap.show");

impl SingleInstance {
    pub fn acquire() -> anyhow::Result<Option<Self>> {
        let handle = unsafe { CreateMutexW(None, false, w!("Local\\com.inspire.rapidcap")) }
            .context("create RapidCap instance mutex")?;
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) }.context("close secondary instance mutex")?;
            wake_running_instance();
            return Ok(None);
        }
        listen_for_second_launch();
        Ok(Some(Self(handle)))
    }
}

/// A second launch asks the running instance to show its panel. The running
/// process may be hidden in the tray with no title to find, so a named event
/// carries the request; the window lookup is only the fallback.
fn wake_running_instance() {
    let Ok(event) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, SHOW_EVENT) }) else {
        activate_existing_window();
        return;
    };
    unsafe {
        // This process was just launched by the user, so it owns the
        // foreground right; hand it over or the panel opens behind.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = SetEvent(event);
        let _ = CloseHandle(event);
    }
}

fn listen_for_second_launch() {
    let Ok(event) = (unsafe { CreateEventW(None, false, false, SHOW_EVENT) }) else {
        return;
    };
    // Raw value: `HANDLE` is not `Send`. Lives for the whole process.
    let event = event.0 as isize;
    thread::spawn(move || {
        loop {
            unsafe { WaitForSingleObject(HANDLE(event as *mut _), INFINITE) };
            show_main_window();
        }
    });
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The panel's window, handed over by GPUI at startup.
///
/// Not a title lookup: the overlay, the HUD and the recording frame are all
/// GPUI windows in this process, and a lookup made while a previous instance is
/// still shutting down finds that one's window instead - measured, that is how
/// the panel ended up unplaced on one launch in five.
static PANEL: OnceLock<isize> = OnceLock::new();

pub fn remember_main_window(handle: isize) {
    let _ = PANEL.set(handle);
}

pub fn panel_handle() -> Option<isize> {
    PANEL.get().copied()
}

/// Run `job` on one worker thread, in the order queued.
///
/// `ShowWindow`/`SetWindowPos` on a GPUI window send WM_SIZE/WM_MOVE to its
/// window procedure at once. Called from GPUI code, that is inside an App
/// update, and GPUI's handler logs "RefCell already borrowed" and drops the
/// event. Called from another thread, the same calls are delivered when the
/// UI thread next pumps messages - after the update - and the worker waits
/// for each one, so the order of the calls is kept.
pub(crate) fn on_window_thread(job: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: std::sync::Mutex<Option<std::sync::mpsc::Sender<Job>>> =
        std::sync::Mutex::new(None);
    let mut queue = QUEUE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let sender = queue.get_or_insert_with(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<Job>();
        let _ = thread::Builder::new()
            .name("window-ops".into())
            .spawn(move || {
                for job in receiver {
                    job();
                }
            });
        sender
    });
    let _ = sender.send(Box::new(job));
}

/// Resolves once every job queued on the window thread before it has run.
/// Wait on it off the UI thread (a background task): the UI thread has to
/// keep pumping messages for those jobs to finish.
pub(crate) fn window_thread_flushed() -> std::sync::mpsc::Receiver<()> {
    let (sender, receiver) = std::sync::mpsc::channel();
    on_window_thread(move || {
        let _ = sender.send(());
    });
    receiver
}

/// Hide a window from the window thread, so the deactivation and hide it
/// sends reach GPUI after the current update and while the window is still
/// registered.
pub(crate) fn hide_window_later(handle: isize) {
    on_window_thread(move || unsafe {
        let _ = ShowWindow(HWND(handle as *mut _), SW_HIDE);
    });
}

fn panel() -> Option<HWND> {
    PANEL.get().map(|handle| HWND(*handle as *mut _))
}

/// Centre the panel at an exact client size.
///
/// GPUI cannot be trusted with this one. It creates every window at
/// `CW_USEDEFAULT` and then applies the requested bounds - but only if the
/// centre of those bounds resolves back to the same monitor it picked, and when
/// that check fails it silently substitutes a half-screen default. Measured on
/// this machine: four launches in five opened the panel at 1300x1389 instead of
/// 400x302, and the fifth only came out right because `Window::resize` won the
/// race.
pub fn place_main_window(client_width: f32, client_height: f32) {
    let Some(window) = panel() else { return };
    let scale = unsafe { GetDpiForWindow(window) } as f32 / 96.0;
    let mut frame = RECT::default();
    let mut client = RECT::default();
    if unsafe { GetWindowRect(window, &mut frame) }.is_err()
        || unsafe { GetClientRect(window, &mut client) }.is_err()
    {
        return;
    }
    // The invisible resize border is whatever Windows says it is, so measure it
    // rather than deriving it from the style.
    let chrome_x = (frame.right - frame.left) - client.right;
    let chrome_y = (frame.bottom - frame.top) - client.bottom;
    let width = (client_width * scale).round() as i32 + chrome_x;
    let height = (client_height * scale).round() as i32 + chrome_y;

    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        info.rcWork
    } else {
        return;
    };
    let x = work.left + ((work.right - work.left) - width) / 2;
    let y = work.top + ((work.bottom - work.top) - height) / 2;
    unsafe {
        let _ = SetWindowPos(
            window,
            None,
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Change the panel's height without moving its top-left corner.
///
/// Distinct from [`place_main_window`], which re-centres: that is right once at
/// launch and wrong every time after, because the panel is a window the user
/// drags into a corner and leaves there. Growing it should push the bottom edge
/// down, not throw it back to the middle of the screen.
///
/// The one exception is a bottom edge that would leave the work area, which is
/// the normal case for a panel parked near the taskbar. Then the window slides
/// up by exactly as much as it overflowed.
pub fn resize_main_window(client_width: f32, client_height: f32) {
    let Some(window) = panel() else { return };
    let scale = unsafe { GetDpiForWindow(window) } as f32 / 96.0;
    let mut frame = RECT::default();
    let mut client = RECT::default();
    if unsafe { GetWindowRect(window, &mut frame) }.is_err()
        || unsafe { GetClientRect(window, &mut client) }.is_err()
    {
        return;
    }
    let chrome_x = (frame.right - frame.left) - client.right;
    let chrome_y = (frame.bottom - frame.top) - client.bottom;
    let width = (client_width * scale).round() as i32 + chrome_x;
    let height = (client_height * scale).round() as i32 + chrome_y;
    if width == frame.right - frame.left && height == frame.bottom - frame.top {
        return;
    }

    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // Top-left stays anchored; a screen that grows past the work area's
    // right or bottom edge is pulled back inside it.
    let mut x = frame.left;
    let mut y = frame.top;
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let work = info.rcWork;
        x = x.min(work.right - width).max(work.left);
        y = y.min(work.bottom - height).max(work.top);
    }
    unsafe {
        let _ = SetWindowPos(
            window,
            None,
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn activate_existing_window() {
    // ponytail: title lookup is enough for one-window app; add IPC only if routing grows.
    for _ in 0..20 {
        if let Ok(window) = unsafe { FindWindowW(PCWSTR::null(), w!("RapidCap")) } {
            unsafe {
                let _ = ShowWindow(window, SW_RESTORE);
                let _ = SetForegroundWindow(window);
            }
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// Make the panel a fixed size: no resize grip, no maximize, no double-click
/// zoom.
///
/// Done by editing the HWND style rather than by `WindowOptions::is_resizable`,
/// which this GPUI build honours by dropping `WS_THICKFRAME` at creation - and
/// on a window that is already `appears_transparent` that leaves a frameless
/// style Windows never shows. Same failure as `titlebar: None`, noted in
/// `open_main_window`.
pub fn lock_window_size() {
    let Some(window) = panel() else { return };
    let style = unsafe { GetWindowLongPtrW(window, GWL_STYLE) };
    let fixed = style & !((WS_THICKFRAME.0 | WS_MAXIMIZEBOX.0) as isize);
    if fixed == style {
        return;
    }
    unsafe {
        SetWindowLongPtrW(window, GWL_STYLE, fixed);
        let _ = SetWindowPos(
            window,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Where the cursor sits inside the panel, in screen pixels from its top-left
/// corner. Recorded when a titlebar drag starts; [`drag_main_window`] puts the
/// panel back under that same point on every move.
pub fn window_drag_grab() -> Option<(i32, i32)> {
    let window = panel()?;
    let mut rect = RECT::default();
    unsafe { GetWindowRect(window, &mut rect) }.ok()?;
    let mut cursor = POINT::default();
    unsafe { GetCursorPos(&mut cursor) }.ok()?;
    Some((cursor.x - rect.left, cursor.y - rect.top))
}

/// Move the panel so the cursor keeps holding it at `grab`.
///
/// The panel is dragged by hand rather than by answering `WM_NCHITTEST` with
/// `HTCAPTION`: that hands the drag to `DefWindowProc`'s modal move loop, and
/// something inside this window cancels the loop - measured, the panel tracked
/// the cursor the whole way and then snapped back to its starting rect the
/// instant the button came up. GPUI's own `Window::start_window_move` is no
/// help either; it is implemented for Wayland and X11 only and does nothing at
/// all on Windows.
pub fn drag_main_window(grab: (i32, i32)) {
    on_window_thread(move || drag_now(grab));
}

fn drag_now(grab: (i32, i32)) {
    let Some(window) = panel() else { return };
    let mut cursor = POINT::default();
    if unsafe { GetCursorPos(&mut cursor) }.is_err() {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            window,
            None,
            cursor.x - grab.0,
            cursor.y - grab.1,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Whether the panel is allowed to show up in a recording.
///
/// The other half of hiding it. Someone who has turned the hide off wants the
/// panel left where it is, not a picture of it in the file, and this is the
/// same affinity the HUD and the frame already carry - only put back
/// afterwards, because a window that keeps it prints black to every capture
/// path there is, including a deliberate screenshot of the panel.
pub fn set_panel_recordable(recordable: bool) {
    let Some(window) = panel() else { return };
    let affinity = if recordable {
        WDA_NONE
    } else {
        WDA_EXCLUDEFROMCAPTURE
    };
    // SAFETY: the window belongs to this process, which is what the call
    // requires.
    let _ = unsafe { SetWindowDisplayAffinity(window, affinity) };
}

pub fn hide_main_window() {
    on_window_thread(|| {
        if let Some(window) = panel() {
            unsafe {
                let _ = ShowWindow(window, SW_HIDE);
            }
        }
    });
}

/// Put the panel back on screen.
///
/// `hide_main_window` takes it away with `ShowWindow(SW_HIDE)`, and a hidden
/// window is not something GPUI's `activate_window` brings back - it raises and
/// focuses, both no-ops while `WS_VISIBLE` is off. So the un-hide has to happen
/// here, on the same handle the hide used.
///
/// `SetForegroundWindow` is allowed to fail: Windows refuses it when another
/// process holds the foreground lock. Bouncing through `HWND_TOPMOST` is the
/// documented way to at least get the window in front of the user, which is
/// what "Show" on a tray menu is asking for.
pub fn show_main_window() {
    on_window_thread(show_now);
}

fn show_now() {
    let Some(window) = panel() else {
        activate_existing_window();
        return;
    };
    unsafe {
        let _ = ShowWindow(window, SW_SHOW);
        let _ = ShowWindow(window, SW_RESTORE);
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        let _ = SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        let _ = SetWindowPos(window, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
        let _ = SetForegroundWindow(window);
    }
}

/// The red rectangle that outlines what is being recorded.
///
/// One layered window with the middle cut out, not four GPUI windows. The four
/// windows were the first attempt and they measured badly: GPUI takes window
/// bounds in *logical* pixels and inflates them by the invisible resize border,
/// so a 3px physical edge came out 4px wide on the sides and 30px tall on the
/// top and bottom, offset from the region it was supposed to trace. There is no
/// GPUI knob for "give me exactly these device pixels".
///
/// `WS_EX_TRANSPARENT` keeps clicks going through to whatever is being recorded,
/// `WS_EX_NOACTIVATE` keeps it from stealing focus, and `SetWindowRgn` punches
/// out the interior so the frame never covers a pixel of the capture.
static FRAME_WINDOW: OnceLock<isize> = OnceLock::new();

fn frame_window() -> Option<HWND> {
    let existing = FRAME_WINDOW.get().map(|handle| HWND(*handle as *mut _));
    if existing.is_some() {
        return existing;
    }
    let class = w!("RapidCapRecordingFrame");
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.ok()?.0);
    let brush = unsafe { CreateSolidBrush(COLORREF(frame_colour())) };
    unsafe extern "system" fn proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(window, message, w, l) }
    }
    let window_class = WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: instance,
        lpszClassName: class,
        hbrBackground: brush,
        ..Default::default()
    };
    // A second registration of the same class fails harmlessly; the window
    // creation below is the part that has to succeed.
    unsafe { RegisterClassW(&window_class) };
    let window = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            class,
            w!("RapidCap recording frame"),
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
    }
    .ok()?;
    unsafe {
        // Accent at 90%, as the Mac draws the frame.
        let _ = SetLayeredWindowAttributes(window, COLORREF(0), 230, LWA_ALPHA);
        // The rounding comes from the window region below; DWM's own 8px
        // corner would be drawn on top of it and soften the ring a second time.
        let square = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &raw const square as *const _,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
    }
    exclude_from_capture(window.0 as isize);
    let _ = FRAME_WINDOW.set(window.0 as isize);
    Some(window)
}

/// The frame colour as the `0x00bbggrr` GDI wants.
///
/// Accent blue, not `theme::rec()`. The frame is the biggest thing on the
/// display while a capture runs, and a red rectangle that size reads as an
/// error rather than as "this is being recorded" - ShareX draws a cool border
/// for the same reason. The red dot in the HUD still says recording.
pub(super) fn frame_colour() -> u32 {
    let colour = gpui::Rgba::from(crate::theme::accent());
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    channel(colour.r) | (channel(colour.g) << 8) | (channel(colour.b) << 16)
}

/// Frame stroke and corner radius, in logical pixels, as on the Mac.
const FRAME_LOGICAL: f32 = 2.0;
const FRAME_RADIUS: f32 = 8.0;

/// Trace `region` with a rounded accent ring, in device pixels.
///
/// The width is the Mac's 2 logical pixels at the DPI of the region's own
/// display; `_thickness` is the shared signature's physical width and is not
/// what Windows draws.
pub fn show_recording_frame(region: &PhysicalRegion, _thickness: u32) {
    let Some(window) = frame_window() else { return };
    let centre = POINT {
        x: region.x + region.width as i32 / 2,
        y: region.y + region.height as i32 / 2,
    };
    let monitor = unsafe { MonitorFromPoint(centre, MONITOR_DEFAULTTONEAREST) };
    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let scale = dpi_x as f32 / 96.0;
    let thickness = ((FRAME_LOGICAL * scale).round() as i32).max(1);
    let radius = (FRAME_RADIUS * scale).round() as i32;
    let width = region.width as i32 + thickness * 2;
    let height = region.height as i32 + thickness * 2;

    unsafe {
        // `CreateRoundRectRgn` excludes its right and bottom edges, hence +1,
        // and takes the ellipse's diameter rather than the radius.
        let outer_d = (radius + thickness) * 2;
        let outer = CreateRoundRectRgn(0, 0, width + 1, height + 1, outer_d, outer_d);
        let inner = CreateRoundRectRgn(
            thickness,
            thickness,
            width - thickness + 1,
            height - thickness + 1,
            radius * 2,
            radius * 2,
        );
        CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF);
        let _ = DeleteObject(inner.into());
        // Ownership of `outer` passes to the window on success.
        if SetWindowRgn(window, Some(outer), false) == 0 {
            let _ = DeleteObject(outer.into());
        }
        let _ = SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            region.x - thickness,
            region.y - thickness,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

pub fn hide_recording_frame() {
    if let Some(window) = frame_window() {
        unsafe {
            let _ = ShowWindow(window, SW_HIDE);
        }
    }
}

/// Keep a window on screen but out of anything recording that screen.
///
/// `ddagrab` reads the composited desktop, so the chrome the app holds over a
/// take - the recording bar and the frame tracing the region - was landing in
/// the file the user came for. `WDA_EXCLUDEFROMCAPTURE` cuts the window out of
/// what the duplication API hands over while leaving it visible to the person
/// using it.
///
/// Only for windows that are up *while* a recording runs. The region overlay is
/// not one: it closes before the recorder starts, has never appeared in a file,
/// and the affinity hides a window from every capture path there is - including
/// the screenshots the interaction checks take of it, which is coverage paid for
/// nothing.
///
/// Windows 10 2004 is where this affinity arrived; on anything older the call
/// fails and the chrome keeps showing up, which is the behaviour that was there
/// before. Nothing else in the recording depends on it, so a failure is not
/// worth aborting a take over.
pub fn exclude_from_capture(handle: isize) {
    // RAPIDCAP_CAPTURABLE=1 leaves overlays visible to screen capture, so the
    // UI itself can be screenshotted while checking it.
    if std::env::var_os("RAPIDCAP_CAPTURABLE").is_some() {
        return;
    }
    // SAFETY: the window belongs to this process, which is what the call
    // requires.
    let _ = unsafe { SetWindowDisplayAffinity(HWND(handle as *mut _), WDA_EXCLUDEFROMCAPTURE) };
}

/// Put a GPUI window exactly where it was asked to go, in device pixels.
///
/// GPUI's `window_bounds` are logical, so on any display above 100% scaling a
/// region measured in device pixels lands somewhere else entirely. Sizing the
/// `HWND` afterwards sidesteps the conversion.
pub fn place_window(handle: isize, x: i32, y: i32, width: i32, height: i32) {
    let window = HWND(handle as *mut _);
    unsafe {
        // A transparent GPUI popup still gets the Windows 11 border and corner
        // radius drawn around it - measured, that is the ghost rounded
        // rectangle that framed the recording bar.
        let square = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &raw const square as *const _,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let none = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_BORDER_COLOR,
            &raw const none as *const _ as *const _,
            size_of::<u32>() as u32,
        );
        // Measured on the recording bar: window 360x44, client 344x36, style
        // `0x94c00000` - `WS_CAPTION` is set even though GPUI asks for a
        // `WindowKind::PopUp` with `WINDOW_STYLE(0x0)`. That caption frame is the
        // 1px grey line across the top of the bar, and `DWMWA_BORDER_COLOR` does
        // not remove it. Stripping the frame bits does, and a popup has no
        // non-client area left to draw.
        let style = (GetWindowLongPtrW(window, GWL_STYLE) as u32 | WS_POPUP.0)
            & !(WS_CAPTION.0 | WS_THICKFRAME.0 | WS_SYSMENU.0);
        SetWindowLongPtrW(window, GWL_STYLE, style as isize);
        let _ = SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// The monitor under the cursor, as a GPUI display and a capture rectangle.
pub fn monitor_under_cursor() -> anyhow::Result<(DisplayId, PhysicalRegion)> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }?;
    monitor_at(point)
}

/// The top-level window under the cursor, skipping RapidCap's own: the same
/// visible, uncloaked list and hit test the selection overlay uses.
pub fn window_under_cursor() -> anyhow::Result<CaptureTarget> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }?;
    let windows = super::window_rects::visible_windows();
    let hit = super::window_rects::topmost_at(&windows, (point.x, point.y))
        .context("no window under the cursor")?;
    capture_target_for_hwnd(HWND(hit.hwnd as *mut _))
}

/// The monitor a capture rectangle sits on, by its centre.
///
/// The cursor is the wrong question once a selection can cross monitors: the
/// pointer has moved on by the time the recording bar opens, and a region
/// dragged across a seam belongs to whichever display holds most of it - which
/// is what the centre point picks.
pub fn monitor_containing(region: &PhysicalRegion) -> anyhow::Result<(DisplayId, PhysicalRegion)> {
    monitor_at(POINT {
        x: region.x + region.width as i32 / 2,
        y: region.y + region.height as i32 / 2,
    })
}

/// The union of every monitor, in the same space `monitor_at` reports.
///
/// The origin is not (0, 0). A display placed left of or above the primary one
/// puts it negative, which is why the selection overlay is positioned from this
/// rectangle rather than sized from it.
pub fn virtual_screen() -> PhysicalRegion {
    // SAFETY: `GetSystemMetrics` takes no pointers and cannot fail - an index it
    // does not know returns 0 - and these four are documented as the bounding
    // box of the whole desktop.
    unsafe {
        PhysicalRegion {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN) as u32,
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN) as u32,
        }
    }
}

/// The monitor nearest a point, as a GPUI display and a capture rectangle.
///
/// `HMONITOR` is what GPUI's Windows backend hands out as a `DisplayId`, so the
/// handle goes straight across; `rcMonitor` is already in the virtual-screen
/// space `PhysicalRegion` uses.
fn monitor_at(point: POINT) -> anyhow::Result<(DisplayId, PhysicalRegion)> {
    let monitor: HMONITOR = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT::default(),
        rcWork: RECT::default(),
        dwFlags: 0,
    };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.ok()?;
    let bounds = info.rcMonitor;
    Ok((
        DisplayId::new(monitor.0 as isize as u64),
        PhysicalRegion {
            x: bounds.left,
            y: bounds.top,
            width: (bounds.right - bounds.left) as u32,
            height: (bounds.bottom - bounds.top) as u32,
        },
    ))
}

/// A monitor's device name (`\\.\DISPLAY1`) and its rectangle.
fn monitor_named(monitor: HMONITOR) -> Option<(String, PhysicalRegion)> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `info` is a MONITORINFOEXW with `cbSize` saying so, which is
    // what tells the call it may write the device name after the base struct.
    unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo as *mut MONITORINFO) }
        .ok()
        .ok()?;
    let len = info
        .szDevice
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(info.szDevice.len());
    let bounds = info.monitorInfo.rcMonitor;
    Some((
        String::from_utf16_lossy(&info.szDevice[..len]),
        PhysicalRegion {
            x: bounds.left,
            y: bounds.top,
            width: (bounds.right - bounds.left) as u32,
            height: (bounds.bottom - bounds.top) as u32,
        },
    ))
}

/// `region` as "Repeat area" stores it: on the display holding its centre,
/// in that display's own pixels.
pub fn remembered_region(region: &PhysicalRegion) -> Option<LastRegion> {
    let centre = POINT {
        x: region.x + region.width as i32 / 2,
        y: region.y + region.height as i32 / 2,
    };
    // SAFETY: takes a point by value; NEAREST always returns a monitor.
    let monitor = unsafe { MonitorFromPoint(centre, MONITOR_DEFAULTTONEAREST) };
    let (display, bounds) = monitor_named(monitor)?;
    Some(LastRegion {
        display,
        x: region.x - bounds.x,
        y: region.y - bounds.y,
        width: region.width,
        height: region.height,
    })
}

/// The stored rectangle back in virtual-screen pixels, if its display is
/// still attached and still holds the whole rectangle.
pub fn recall_region(last: &LastRegion) -> Option<PhysicalRegion> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: `data` is the `&mut Vec` passed below, alive for the call.
        let found = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        found.push(monitor);
        true.into()
    }
    let mut monitors = Vec::<HMONITOR>::new();
    // SAFETY: the callback only runs inside this call, while `monitors` lives.
    unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut monitors as *mut Vec<HMONITOR> as isize),
        )
    }
    .ok()
    .ok()?;
    let named: Vec<(String, PhysicalRegion)> =
        monitors.into_iter().filter_map(monitor_named).collect();
    let (_, bounds) = named.iter().find(|(name, _)| *name == last.display)?;
    let displays: Vec<PhysicalRegion> = named.iter().map(|(_, region)| region.clone()).collect();
    region_on(last, bounds, &displays)
}

/// `last` placed relative to its display at `bounds`, or `None` when some of
/// it would fall off every display: a clipped rectangle would not be the same
/// pixel size. A rectangle drawn across two displays stays valid while both
/// are there. Displays never overlap, so covered area adds up exactly.
fn region_on(
    last: &LastRegion,
    bounds: &PhysicalRegion,
    displays: &[PhysicalRegion],
) -> Option<PhysicalRegion> {
    let region = PhysicalRegion {
        x: bounds.x + last.x,
        y: bounds.y + last.y,
        width: last.width,
        height: last.height,
    };
    let covered: u64 = displays
        .iter()
        .filter_map(|display| region.intersection(display.clone()))
        .map(|part| u64::from(part.width) * u64::from(part.height))
        .sum();
    (covered == u64::from(region.width) * u64::from(region.height)).then_some(region)
}

/// The work area (monitor less the taskbar) and DPI scale of the monitor
/// holding `region`'s centre, or the cursor's monitor without one.
pub fn work_area(region: Option<&PhysicalRegion>) -> Option<(PhysicalRegion, f32)> {
    let point = match region {
        Some(region) => POINT {
            x: region.x + region.width as i32 / 2,
            y: region.y + region.height as i32 / 2,
        },
        None => {
            let mut point = POINT::default();
            unsafe { GetCursorPos(&mut point) }.ok()?;
            point
        }
    };
    let monitor: HMONITOR = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.ok().ok()?;
    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let work = info.rcWork;
    Some((
        PhysicalRegion {
            x: work.left,
            y: work.top,
            width: (work.right - work.left) as u32,
            height: (work.bottom - work.top) as u32,
        },
        dpi_x as f32 / 96.0,
    ))
}

/// Show a window opened hidden, once it is where it belongs.
pub fn show_window(handle: isize, activate: bool) {
    let window = HWND(handle as *mut _);
    unsafe {
        let _ = ShowWindow(window, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
        if activate {
            force_foreground(window);
        }
    }
}

/// `SetForegroundWindow`, and when Windows refuses it (a hotkey fired while
/// another app held the foreground), the standard fallback: join the
/// foreground thread's input queue for the call, so the switch is allowed.
fn force_foreground(window: HWND) {
    use windows::Win32::{
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow},
    };
    unsafe {
        let _ = SetForegroundWindow(window);
        let front = GetForegroundWindow();
        if front == window {
            return;
        }
        let theirs = GetWindowThreadProcessId(front, None);
        let ours = GetCurrentThreadId();
        let attached =
            theirs != 0 && theirs != ours && AttachThreadInput(ours, theirs, true).as_bool();
        let _ = BringWindowToTop(window);
        let _ = SetForegroundWindow(window);
        if attached {
            let _ = AttachThreadInput(ours, theirs, false);
        }
        if GetForegroundWindow() != window {
            tracing::warn!("could not bring the RapidCap window to the foreground");
        }
    }
}

/// Mark a window as never taking activation, so clicks on it leave focus
/// where the user had it.
pub fn set_no_activate(handle: isize) {
    let window = HWND(handle as *mut _);
    unsafe {
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32
            | WS_EX_NOACTIVATE.0
            | WS_EX_TOOLWINDOW.0
            | WS_EX_TOPMOST.0;
        SetWindowLongPtrW(window, GWL_EXSTYLE, style as isize);
    }
}

/// Hand a folder or a file to the shell.
///
/// The verb is `open` either way: Explorer takes a directory, the registered
/// handler takes a file. Nothing here needs to know which one it was given.
pub fn open_path(path: &Path) -> anyhow::Result<()> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        anyhow::bail!("ShellExecuteW failed with code {}", result.0 as isize);
    }
    Ok(())
}

/// Open the folder holding `path` with `path` already picked out.
///
/// Not `open_path` on the parent: that opens the folder and leaves the user to
/// find the file, which is the whole thing the gallery's Show in folder is for.
/// Explorer's `/select` does both in one step, and it is the only route to it -
/// there is no verb for "reveal" and `SHOpenFolderAndSelectItems` wants an
/// `ITEMIDLIST` pair to say what `/select` says in one string.
pub fn reveal_path(path: &Path) -> anyhow::Result<()> {
    // Quoted, because a capture folder under Documents almost always has a
    // space in it and Explorer splits its command line on those.
    let mut parameters: Vec<u16> = "/select,\"".encode_utf16().collect();
    parameters.extend(path.as_os_str().encode_wide());
    parameters.extend("\"\0".encode_utf16());
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            w!("explorer.exe"),
            PCWSTR(parameters.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        anyhow::bail!("ShellExecuteW failed with code {}", result.0 as isize);
    }
    Ok(())
}

/// Start a file drag of `path`, as Explorer would: drop it on a chat, a mail
/// or a folder. The OLE drag loop runs on its own STA thread, so the UI
/// thread keeps painting (a playing video keeps playing) during the drag.
pub fn drag_file_out(path: &Path) {
    let path = path.to_path_buf();
    thread::spawn(move || {
        if let Err(error) = drag_on_this_thread(&path) {
            tracing::warn!(%error, path = %path.display(), "drag capture out");
        }
    });
}

fn drag_on_this_thread(path: &Path) -> anyhow::Result<()> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: OLE is initialised for this thread only and released below;
    // `wide` is a NUL-terminated path alive for the calls; the COM objects
    // are reference-counted and dropped before `OleUninitialize`.
    unsafe {
        OleInitialize(None).context("OLE for the drag thread")?;
        let dragged = (|| -> anyhow::Result<()> {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)
                .context("shell item for the capture")?;
            let data: IDataObject = item
                .BindToHandler(None, &BHID_DataObject)
                .context("data object for the capture")?;
            SHDoDragDrop(None, &data, None, DROPEFFECT_COPY).context("drag the capture out")?;
            Ok(())
        })();
        OleUninitialize();
        dragged
    }
}

/// Delete to the Recycle Bin.
///
/// `std::fs::remove_file` would be one line and would be wrong: the gallery
/// deletes on a single click with no confirmation, so the undo has to be the
/// shell's. `SHFileOperationW` is the old API and `IFileOperation` the current
/// one, but the new one needs COM initialised on this thread and an apartment
/// this process does not otherwise have - for one flag, that is the whole
/// reason the old call is still here.
///
/// The first four flags together are what makes it silent: `ALLOWUNDO` is the
/// Recycle Bin, and the other three suppress the confirmation dialog, the
/// progress window and the error box - none of which may appear over a panel
/// that is always on top.
///
/// `WANTNUKEWARNING` is the one exception. A file bigger than the Recycle Bin
/// cannot be recycled, and with `NOCONFIRMATION` alone the shell destroys it
/// without asking - a long recording gone for good on one click. This flag
/// brings back the prompt for exactly that case and no other.
pub fn move_to_trash(path: &Path) -> anyhow::Result<()> {
    // `pFrom` is a *list*, terminated by an empty string on top of its own
    // terminator. One trailing NUL deletes nothing and reports success.
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.push(0);
    from.push(0);
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0
            | FOF_NOCONFIRMATION.0
            | FOF_SILENT.0
            | FOF_NOERRORUI.0
            | FOF_WANTNUKEWARNING.0) as u16,
        ..Default::default()
    };
    let result = unsafe { SHFileOperationW(&mut operation) };
    if result != 0 {
        anyhow::bail!("SHFileOperationW failed with code {result}");
    }
    // Set when the user answers No to the too-big-to-recycle prompt, or cancels
    // any other dialog the shell shows. Reported rather than swallowed: the caller drops
    // the tile on success, and a tile whose file is still there is worse than
    // an error in the log.
    if operation.fAnyOperationsAborted.as_bool() {
        anyhow::bail!("the shell aborted the delete");
    }
    Ok(())
}

/// Settings › Accessibility › Text size, as a multiplier.
///
/// Windows applies this to its own text and to nothing an app draws itself, so
/// a custom titlebar stays the size it was authored while every native one on
/// the machine grows. The titlebar reads this and scales with them.
///
/// Stored as a percentage from 100 to 225. Absent means nobody has moved the
/// slider, and the clamp keeps a hand-edited registry value from producing a
/// titlebar taller than the panel.
pub fn text_scale() -> f32 {
    static SCALE: OnceLock<f32> = OnceLock::new();
    *SCALE.get_or_init(|| read_text_scale_percent().map_or(1.0, scale_from_percent))
}

/// The square the tray will draw the icon in, in physical pixels.
///
/// `SM_CXSMICON` is DPI-scaled, so this is 16, 20, 24 or 32 at 100%, 125%, 150%
/// and 200% - the four sizes the mark has to survive at. Handing the icon over
/// already that size beats handing over one 32px bitmap and letting the shell
/// resample it.
///
/// Not read once and cached: the taskbar can move to a monitor at a different
/// scale, and this is one syscall per state change.
pub fn tray_icon_size() -> u32 {
    // SAFETY: no arguments, no handles, no out-parameters.
    match unsafe { GetSystemMetrics(SM_CXSMICON) } {
        size if size > 0 => size as u32,
        // Documented to return 0 only on a metric that does not exist, which
        // this one does. Guarded because the alternative is a zero-byte buffer
        // and an icon that fails to build.
        _ => crate::tray::GRID,
    }
}

fn scale_from_percent(percent: u32) -> f32 {
    (percent as f32 / 100.0).clamp(1.0, 2.25)
}

fn read_text_scale_percent() -> Option<u32> {
    let mut key = HKEY::default();
    // SAFETY: `w!` strings are NUL-terminated and static, and the key is closed
    // on every path out.
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Accessibility"),
            None,
            KEY_READ,
            &mut key,
        )
    } != ERROR_SUCCESS
    {
        return None;
    }
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `value` is a `u32` and `size` says so, which is what the DWORD
    // read expects.
    let queried = unsafe {
        RegQueryValueExW(
            key,
            w!("TextScaleFactor"),
            None,
            None,
            Some(&raw mut value as *mut u8),
            Some(&mut size),
        )
    };
    // SAFETY: `key` was opened above and is not used again.
    let _ = unsafe { RegCloseKey(key) };
    (queried == ERROR_SUCCESS).then_some(value)
}

#[cfg(test)]
mod text_scale_tests {
    use super::scale_from_percent;

    #[test]
    fn the_sizes_settings_offers_arrive_unchanged() {
        for (percent, expected) in [(100, 1.0), (125, 1.25), (150, 1.5), (225, 2.25)] {
            assert_eq!(scale_from_percent(percent), expected);
        }
    }

    #[test]
    fn a_value_outside_the_slider_is_clamped_rather_than_trusted() {
        // A hand-edited registry can say anything. Below 100 the titlebar would
        // shrink under its own glyphs; above 225 it would be taller than the
        // panel it sits on.
        assert_eq!(scale_from_percent(0), 1.0);
        assert_eq!(scale_from_percent(50), 1.0);
        assert_eq!(scale_from_percent(10_000), 2.25);
    }
}

#[cfg(test)]
mod repeat_area_tests {
    use super::{LastRegion, PhysicalRegion, region_on};

    #[test]
    fn a_remembered_region_lands_on_its_display_or_not_at_all() {
        let last = LastRegion {
            display: r"\\.\DISPLAY2".into(),
            x: 100,
            y: 50,
            width: 640,
            height: 480,
        };
        let left = PhysicalRegion {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(
            region_on(&last, &left, std::slice::from_ref(&left)),
            Some(PhysicalRegion {
                x: -1820,
                y: 50,
                width: 640,
                height: 480,
            })
        );
        let small = PhysicalRegion {
            x: 0,
            y: 0,
            width: 700,
            height: 500,
        };
        assert_eq!(
            region_on(&last, &small, std::slice::from_ref(&small)),
            None,
            "clipped would change the size"
        );
        // Drawn across the seam of two side-by-side displays.
        let right = PhysicalRegion {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let across = LastRegion {
            x: 1800,
            ..last.clone()
        };
        assert_eq!(
            region_on(&across, &left, &[left.clone(), right]).map(|r| (r.x, r.width)),
            Some((-120, 640))
        );
        assert_eq!(region_on(&across, &left, std::slice::from_ref(&left)), None);
    }
}
