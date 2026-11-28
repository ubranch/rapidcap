//! The top-level windows the selection overlay can snap to, read once when it
//! opens. ShareX-style hover needs a hit-test per mouse move; walking live
//! windows there would also find the overlay itself, so the overlay reads a
//! snapshot taken before it exists.

use rapidcap_capture::PhysicalRegion;

#[derive(Clone, Debug, PartialEq)]
pub struct WindowRect {
    pub hwnd: isize,
    /// DWM extended frame bounds, physical virtual-screen pixels.
    pub region: PhysicalRegion,
    pub process_name: String,
}

/// The first rect in Z order (top-most first) that contains `point`.
pub fn topmost_at(windows: &[WindowRect], point: (i32, i32)) -> Option<&WindowRect> {
    windows
        .iter()
        .find(|window| contains(&window.region, point))
}

fn contains(region: &PhysicalRegion, (x, y): (i32, i32)) -> bool {
    x >= region.x
        && y >= region.y
        && i64::from(x) < i64::from(region.x) + i64::from(region.width)
        && i64::from(y) < i64::from(region.y) + i64::from(region.height)
}

/// `region` cut to `display`; `None` when they do not overlap.
pub fn clip(region: &PhysicalRegion, display: &PhysicalRegion) -> Option<PhysicalRegion> {
    let left = region.x.max(display.x);
    let top = region.y.max(display.y);
    let right = (region.x + region.width as i32).min(display.x + display.width as i32);
    let bottom = (region.y + region.height as i32).min(display.y + display.height as i32);
    (right > left && bottom > top).then(|| PhysicalRegion {
        x: left,
        y: top,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    })
}

#[cfg(not(windows))]
pub fn visible_windows() -> Vec<WindowRect> {
    Vec::new()
}

/// Visible, uncloaked, non-minimized, non-tool top-level windows of other
/// processes, top-most first. The shell desktop is left out: "no window" means
/// the whole display.
#[cfg(windows)]
pub fn visible_windows() -> Vec<WindowRect> {
    use std::{collections::HashMap, mem::size_of, path::Path};

    use windows::{
        Win32::{
            Foundation::{CloseHandle, HWND, LPARAM, RECT},
            Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            System::Threading::{
                GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
            UI::WindowsAndMessaging::{
                EnumWindows, GWL_EXSTYLE, GetClassNameW, GetShellWindow, GetWindowLongPtrW,
                GetWindowThreadProcessId, IsIconic, IsWindowVisible, WS_EX_TOOLWINDOW,
            },
        },
        core::{BOOL, PWSTR},
    };

    struct Walk {
        own_process: u32,
        shell: HWND,
        names: HashMap<u32, String>,
        found: Vec<WindowRect>,
    }

    fn name_of(process_id: u32) -> String {
        let Ok(process) =
            (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) })
        else {
            return String::new();
        };
        let mut buffer = [0_u16; 1024];
        let mut length = buffer.len() as u32;
        let read = unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &raw mut length,
            )
        };
        let _ = unsafe { CloseHandle(process) };
        if read.is_err() {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        Path::new(&path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default()
            .to_owned()
    }

    unsafe extern "system" fn visit(hwnd: HWND, state: LPARAM) -> BOOL {
        let walk = unsafe { &mut *(state.0 as *mut Walk) };
        if hwnd == walk.shell
            || !unsafe { IsWindowVisible(hwnd) }.as_bool()
            || unsafe { IsIconic(hwnd) }.as_bool()
            || unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } & WS_EX_TOOLWINDOW.0 as isize != 0
        {
            return true.into();
        }
        let mut process_id = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut process_id)) };
        if process_id == walk.own_process {
            return true.into();
        }
        let mut cloaked = 0_u32;
        let cloak_read = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            )
        };
        if cloak_read.is_ok() && cloaked != 0 {
            return true.into();
        }
        // The wallpaper layer behind the icons, which is not the shell window.
        let mut class = [0_u16; 16];
        let class_len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
        if String::from_utf16_lossy(&class[..class_len]) == "WorkerW" {
            return true.into();
        }
        let mut rect = RECT::default();
        if unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut rect).cast(),
                size_of::<RECT>() as u32,
            )
        }
        .is_err()
            || rect.right <= rect.left
            || rect.bottom <= rect.top
        {
            return true.into();
        }
        let process_name = walk
            .names
            .entry(process_id)
            .or_insert_with(|| name_of(process_id))
            .clone();
        walk.found.push(WindowRect {
            hwnd: hwnd.0 as isize,
            region: PhysicalRegion {
                x: rect.left,
                y: rect.top,
                width: (rect.right - rect.left) as u32,
                height: (rect.bottom - rect.top) as u32,
            },
            process_name,
        });
        true.into()
    }

    let mut walk = Walk {
        own_process: unsafe { GetCurrentProcessId() },
        shell: unsafe { GetShellWindow() },
        names: HashMap::new(),
        found: Vec::new(),
    };
    if let Err(error) = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut walk as isize)) } {
        tracing::warn!(%error, "could not list windows for the selection overlay");
    }
    walk.found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(hwnd: isize, x: i32, y: i32, width: u32, height: u32) -> WindowRect {
        WindowRect {
            hwnd,
            region: PhysicalRegion {
                x,
                y,
                width,
                height,
            },
            process_name: String::new(),
        }
    }

    #[test]
    fn the_topmost_window_containing_the_point_wins() {
        let stack = [
            window(1, 100, 100, 200, 200),
            window(2, 0, 0, 1000, 800),
            window(3, -1920, 0, 1920, 1080),
        ];
        assert_eq!(topmost_at(&stack, (150, 150)).map(|w| w.hwnd), Some(1));
        assert_eq!(topmost_at(&stack, (50, 50)).map(|w| w.hwnd), Some(2));
        assert_eq!(topmost_at(&stack, (-5, 10)).map(|w| w.hwnd), Some(3));
        // Right and bottom edges are exclusive.
        assert_eq!(topmost_at(&stack, (300, 150)).map(|w| w.hwnd), Some(2));
        assert_eq!(topmost_at(&stack, (1000, 900)), None);
    }

    #[test]
    fn a_window_hanging_off_the_display_is_clipped_to_it() {
        let display = PhysicalRegion {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let maximized = window(1, -8, -8, 1936, 1096).region;
        assert_eq!(clip(&maximized, &display), Some(display.clone()));
        assert_eq!(clip(&window(2, 2000, 0, 10, 10).region, &display), None);
    }

    #[cfg(windows)]
    #[test]
    fn listed_real_windows_all_have_area() {
        let windows = visible_windows();
        assert!(
            windows
                .iter()
                .all(|window| window.region.width > 0 && window.region.height > 0)
        );
    }
}
