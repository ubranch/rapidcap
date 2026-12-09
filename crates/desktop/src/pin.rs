//! Pin to screen: a borderless, always-on-top image at 1:1 points.
//!
//! Drag anywhere to move, wheel (or Ctrl+wheel / pinch) to scale 10%..400%,
//! Esc or double-click to close, right-click for a native Copy / Save as /
//! Close menu.
//! Several pins can be up at once; each is cut out of screen capture.
//!
//! Every pin owns a private PNG copy of its image, so deleting the source in
//! the gallery breaks nothing; the copy goes when the pin is dropped, and any
//! left by a hard exit are swept at the next start.

use std::path::{Path, PathBuf};

use gpui::{
    App, AppContext as _, Bounds, Context, FocusHandle, Focusable, Global, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, ObjectFit, ParentElement as _, Render,
    ScrollWheelEvent, Styled as _, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions, div, img, point, prelude::*, px, size,
};
use rapidcap_capture::{PhysicalRegion, write_clipboard_image};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::{
    Foundation::{HWND, POINT},
    System::{RemoteDesktop::ProcessIdToSessionId, Threading::GetCurrentProcessId},
    UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MF_STRING, SetForegroundWindow,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    },
};
use windows::core::{HSTRING, PCSTR, w};

use crate::i18n::t;
use crate::platform::{exclude_from_capture, outside_update, place_window, work_area};
use crate::theme;

const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 4.0;
const PREFIX: &str = "pin-";

/// Where pin copies live.
struct PinDir(PathBuf);

impl Global for PinDir {}

/// Remember the folder for pin copies and sweep any a hard exit left there.
///
/// One folder per Windows session: two sessions of one account share
/// `temp_dir`, and `SingleInstance` only guards within a session, so a
/// shared folder would let one session's sweep delete the other's pins.
pub fn install(cx: &mut App, temp_dir: PathBuf) {
    let mut session = 0u32;
    let _ = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    let dir = temp_dir.join(format!("pins-{session}"));
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(PREFIX) && name.ends_with(".png") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    cx.set_global(PinDir(dir));
}

/// A fresh path for one pin's copy.
pub fn new_copy_path(cx: &App) -> std::io::Result<PathBuf> {
    let dir = cx
        .try_global::<PinDir>()
        .map(|dir| dir.0.clone())
        .unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(format!(
        "{PREFIX}{}.png",
        chrono::Local::now().format("%Y%m%d-%H%M%S-%f")
    )))
}

/// The zoom after one wheel notch: 10% steps, clamped.
pub(crate) fn step_zoom(zoom: f32, scroll_up: bool) -> f32 {
    let next = if scroll_up { zoom * 1.1 } else { zoom / 1.1 };
    next.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Pin `path`, a `width` x `height` pixel PNG the pin now owns. `at` places
/// the image over the area it came from; without it the pin opens centred
/// on the pointer's monitor.
pub fn open_pin(
    cx: &mut App,
    path: PathBuf,
    width: u32,
    height: u32,
    at: Option<&PhysicalRegion>,
) -> anyhow::Result<()> {
    let Some((work, scale)) = work_area(at) else {
        let _ = std::fs::remove_file(&path);
        anyhow::bail!("no monitor for the pin");
    };
    let natural = size(px(width as f32 / scale), px(height as f32 / scale));
    let (x, y) = match at {
        Some(region) => (region.x as f32, region.y as f32),
        None => (
            work.x as f32 + (work.width as f32 - width as f32) / 2.0,
            work.y as f32 + (work.height as f32 - height as f32) / 2.0,
        ),
    };
    // From here the pin owns the file: dropping it deletes the copy.
    let mut owned = Some(path);
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(x / scale), px(y / scale)),
                size: natural,
            })),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Opaque,
            app_id: Some("com.inspire.rapidcap.pin".into()),
            ..Default::default()
        },
        |window, cx| {
            cx.new(|cx| {
                let pin = Pin {
                    path: owned.take().unwrap_or_default(),
                    width,
                    height,
                    natural,
                    zoom: 1.0,
                    focus: cx.focus_handle(),
                };
                window.focus(&pin.focus, cx);
                pin
            })
        },
    );
    if let Some(path) = owned {
        let _ = std::fs::remove_file(path);
    }
    let handle = handle?;
    if let Some(hwnd) = handle.update(cx, |_, window, _| hwnd(window))? {
        let (x, y) = (x.round() as i32, y.round() as i32);
        let (width, height) = (width as i32, height as i32);
        outside_update(cx, move || place_window(hwnd, x, y, width, height));
        exclude_from_capture(hwnd);
    }
    Ok(())
}

/// Pin an image file at its pixel size, through a private copy.
pub fn pin_file(cx: &mut App, path: &Path) -> anyhow::Result<()> {
    let rgba = image::open(path)?.into_rgba8();
    let (width, height) = rgba.dimensions();
    let copy = new_copy_path(cx)?;
    rgba.save_with_format(&copy, image::ImageFormat::Png)?;
    open_pin(cx, copy, width, height, None)
}

fn hwnd(window: &Window) -> Option<isize> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(isize::from(handle.hwnd)),
        _ => None,
    }
}

pub struct Pin {
    path: PathBuf,
    width: u32,
    height: u32,
    natural: gpui::Size<gpui::Pixels>,
    zoom: f32,
    focus: FocusHandle,
}

impl Drop for Pin {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Focusable for Pin {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Pin {
    fn zoom_by(&mut self, scroll_up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let zoom = step_zoom(self.zoom, scroll_up);
        if zoom == self.zoom {
            return;
        }
        self.zoom = zoom;
        window.resize(size(self.natural.width * zoom, self.natural.height * zoom));
        cx.notify();
    }

    /// Pixels only: the PNG is the pin's private copy and goes with the pin,
    /// so a file reference on the clipboard would dangle.
    fn copy(&self) {
        let result = image::open(&self.path)
            .map_err(|error| error.to_string())
            .and_then(|image| {
                write_clipboard_image(&image.into_rgba8(), self.width, self.height)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = result {
            tracing::error!(%error, "copy pin");
        }
    }

    fn save_as(&mut self, cx: &mut Context<Self>) {
        let source = self.path.clone();
        let directory = dirs_pictures().unwrap_or_default();
        let name = format!(
            "RapidCap {}.png",
            chrono::Local::now().format("%Y-%m-%d %H-%M-%S")
        );
        let picked = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn(async move |_, _| {
            if let Ok(Ok(Some(target))) = picked.await
                && let Err(error) = std::fs::copy(&source, &target)
            {
                tracing::error!(%error, "save pin");
            }
        })
        .detach();
    }
}

/// The user's Pictures folder, as a starting place for Save as.
fn dirs_pictures() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("Pictures"))
}

/// The right-click menu's choices, as Win32 command ids.
const MENU_COPY: usize = 1;
const MENU_SAVE: usize = 2;
const MENU_CLOSE: usize = 3;

/// Native menus follow uxtheme's per-app mode, which is light unless asked.
/// RapidCap is always dark, so force it once through the undocumented
/// `SetPreferredAppMode` (ordinal 135, 2 = ForceDark) and `FlushMenuThemes`
/// (136). Builds without them keep the light menu.
fn dark_menus() {
    static ONCE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| unsafe {
        let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll")) else {
            return;
        };
        if let Some(set_mode) = GetProcAddress(uxtheme, PCSTR(135 as *const u8)) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
            set_mode(2);
        }
        if let Some(flush) = GetProcAddress(uxtheme, PCSTR(136 as *const u8)) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
            flush();
        }
    });
}

/// A native popup menu at the cursor. It is its own top-level window, so it
/// is whole and clickable however small the pin is. Returns the picked id.
fn context_menu(hwnd: isize) -> Option<usize> {
    dark_menus();
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (id, label) in [
            (MENU_COPY, t("Copy")),
            (MENU_SAVE, t("Save as")),
            (MENU_CLOSE, t("Close")),
        ] {
            let _ = AppendMenuW(menu, MF_STRING, id, &HSTRING::from(label));
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let owner = HWND(hwnd as *mut _);
        // Without this the menu does not close when the user clicks away.
        let _ = SetForegroundWindow(owner);
        let picked = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            at.x,
            at.y,
            None,
            owner,
            None,
        );
        let _ = DestroyMenu(menu);
        usize::try_from(picked.0).ok().filter(|id| *id != 0)
    }
}

impl Render for Pin {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The window is exactly the image; the 1 px border is drawn over its
        // edge, so nothing opaque is painted outside the picture.
        div()
            .image_cache(gpui::retain_all("pin-image"))
            .id("pin")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .border(px(1.0))
            .border_color(theme::border_card())
            .on_key_down(|event: &KeyDownEvent, window, _| {
                if event.keystroke.key == "escape" {
                    window.remove_window();
                }
            })
            .child(
                img(self.path.clone())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Fill),
            )
            .on_mouse_down(MouseButton::Left, |event: &MouseDownEvent, window, _| {
                if event.click_count >= 2 {
                    window.remove_window();
                } else {
                    window.start_window_move();
                }
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    let Some(handle) = hwnd(window) else {
                        return;
                    };
                    match context_menu(handle) {
                        Some(MENU_COPY) => this.copy(),
                        Some(MENU_SAVE) => this.save_as(cx),
                        Some(MENU_CLOSE) => window.remove_window(),
                        _ => {}
                    }
                }),
            )
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, window, cx| {
                let delta = event.delta.pixel_delta(px(16.0));
                if delta.y != px(0.0) {
                    this.zoom_by(delta.y > px(0.0), window, cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_steps_ten_percent_and_clamps() {
        assert!((step_zoom(1.0, true) - 1.1).abs() < 1e-6);
        assert!((step_zoom(1.0, false) - 1.0 / 1.1).abs() < 1e-6);
        assert_eq!(step_zoom(3.9, true), MAX_ZOOM);
        assert_eq!(step_zoom(0.105, false), MIN_ZOOM);
    }
}
