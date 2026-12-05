//! The after-capture toast, ShareX style: a small card in the corner of the
//! monitor that had the capture, above the taskbar.
//!
//! Topmost, never activated, and cut out of screen capture the way the HUD
//! is. A new capture replaces it; 5s without the pointer on it hides it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FontWeight, IntoElement, ObjectFit,
    ParentElement as _, Render, SharedString, Styled as _, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, div, img, point, prelude::*, px, size,
};
use rapidcap_capture::{CaptureEvent, CaptureTarget, PhysicalRegion, SavedOutput};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::controller::AppController;
use crate::gallery::{Kind, copy_capture};
use crate::i18n::t;
use crate::platform::{exclude_from_capture, open_path, reveal_path, set_no_activate, work_area};
use crate::{controls, preview, theme, thumbs};

const WIDTH: f32 = 320.0;
const HEIGHT: f32 = 96.0;
const THUMB: f32 = 80.0;
const PAD: f32 = 8.0;
/// Gap between the card and the work area's corner.
const MARGIN: f32 = 12.0;
const LIFETIME: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(100);

/// The toast on screen, and the region of the last capture target, which
/// says which monitor the next toast belongs on.
#[derive(Default)]
struct Slot {
    region: Option<PhysicalRegion>,
    window: Option<WindowHandle<Toast>>,
}

impl gpui::Global for Slot {}

/// Show a toast for every saved capture while the setting is on.
pub fn install(cx: &mut App, controller: Entity<AppController>) {
    cx.set_global(Slot::default());
    cx.subscribe(&controller, |_, target: &CaptureTarget, cx| {
        let region = match target {
            CaptureTarget::Region(region) | CaptureTarget::Window { region, .. } => region.clone(),
        };
        cx.global_mut::<Slot>().region = Some(region);
    })
    .detach();
    cx.subscribe(&controller, |controller, event: &CaptureEvent, cx| {
        let CaptureEvent::OutputSaved(output) = event else {
            return;
        };
        let (enabled, thumb_dir) = {
            let controller = controller.read(cx);
            (
                controller.settings().show_capture_toast,
                controller.paths().thumb_dir.clone(),
            )
        };
        if enabled && let Err(error) = show(cx, output, thumb_dir) {
            tracing::warn!(%error, "open capture toast");
        }
    })
    .detach();
}

/// What the title says for a saved file.
fn title(output: &SavedOutput) -> &'static str {
    match Kind::of(&output.path) {
        Some(Kind::Mp4) => t("Video saved"),
        Some(Kind::Gif) => t("GIF saved"),
        _ if output.copied => t("Screenshot copied"),
        _ => t("Screenshot saved"),
    }
}

fn show(cx: &mut App, output: &SavedOutput, thumb_dir: PathBuf) -> anyhow::Result<()> {
    close(cx);
    let region = cx.global::<Slot>().region.clone();
    let (work, scale) =
        work_area(region.as_ref()).ok_or_else(|| anyhow::anyhow!("no monitor for the toast"))?;
    let width = theme::scaled(WIDTH) * scale;
    let height = theme::scaled(HEIGHT) * scale;
    let margin = theme::scaled(MARGIN) * scale;
    let x = work.x as f32 + work.width as f32 - width - margin;
    let y = work.y as f32 + work.height as f32 - height - margin;
    let path = output.path.clone();
    let title = title(output);
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                // Logical; `place_window` below lands the real device pixels.
                origin: point(px(x / scale), px(y / scale)),
                size: size(theme::u(WIDTH), theme::u(HEIGHT)),
            })),
            titlebar: None,
            focus: false,
            show: crate::platform::OPEN_SHOWN,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("com.inspire.rapidcap.toast".into()),
            ..Default::default()
        },
        |_window, cx| cx.new(|cx| Toast::new(cx, path, title, thumb_dir)),
    )?;
    if let Some(hwnd) = handle.update(cx, |_, window, _| hwnd(window))? {
        set_no_activate(hwnd);
        crate::platform::show_placed(
            cx,
            hwnd,
            (
                x.round() as i32,
                y.round() as i32,
                width.round() as i32,
                height.round() as i32,
            ),
            false,
        );
        exclude_from_capture(hwnd);
    }
    cx.global_mut::<Slot>().window = Some(handle);
    Ok(())
}

/// Close the toast on screen, if any.
fn close(cx: &mut App) {
    if let Some(handle) = cx.global_mut::<Slot>().window.take() {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

fn hwnd(window: &Window) -> Option<isize> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(isize::from(handle.hwnd)),
        _ => None,
    }
}

pub struct Toast {
    path: PathBuf,
    title: &'static str,
    thumb_dir: PathBuf,
    thumb: Option<PathBuf>,
    hovered: bool,
    _timer: gpui::Task<()>,
    _thumb: gpui::Task<()>,
}

impl Toast {
    fn new(cx: &mut Context<Self>, path: PathBuf, title: &'static str, thumb_dir: PathBuf) -> Self {
        let source = path.clone();
        let dir = thumb_dir.clone();
        let thumb_task = cx.spawn(async move |this, cx| {
            let thumb = cx
                .background_spawn(async move { thumbnail(&source, &dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.thumb = thumb;
                cx.notify();
            });
        });
        // Counts down only while the pointer is off the card.
        let timer = cx.spawn(async move |this, cx| {
            let mut left = LIFETIME;
            while !left.is_zero() {
                cx.background_executor().timer(TICK).await;
                let Ok(hovered) = this.update(cx, |this, _| this.hovered) else {
                    return;
                };
                if !hovered {
                    left = left.saturating_sub(TICK);
                }
            }
            cx.update(close);
        });
        Self {
            path,
            title,
            thumb_dir,
            thumb: None,
            hovered: false,
            _timer: timer,
            _thumb: thumb_task,
        }
    }
}

fn thumbnail(source: &Path, dir: &Path) -> Option<PathBuf> {
    let modified = std::fs::metadata(source).ok()?.modified().ok()?;
    let kind = Kind::of(source)?;
    let mut cache = thumbs::Cache::open(dir);
    Some(cache.thumb(source, modified, kind)?.image)
}

impl Render for Toast {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name: SharedString = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into();
        let thumb = div()
            .id("toast-thumb")
            .flex_none()
            .size(theme::u(THUMB))
            .rounded(theme::u(8.0))
            .overflow_hidden()
            .bg(theme::bg_well())
            .cursor_pointer()
            .children(
                self.thumb
                    .clone()
                    .map(|thumb| img(thumb).size_full().object_fit(ObjectFit::Cover)),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if let Err(error) = preview::open_preview(cx, &this.path, &this.thumb_dir) {
                    tracing::error!(%error, "open preview from toast");
                }
                close(cx);
            }));
        let actions = div()
            .flex()
            .gap(theme::u(6.0))
            .child(
                controls::action_button("toast-open", t("Open"), false).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Err(error) = open_path(&this.path) {
                            tracing::error!(%error, "open capture from toast");
                        }
                        close(cx);
                    },
                )),
            )
            .child(
                controls::action_button("toast-reveal", t("Show in folder"), false).on_click(
                    cx.listener(|this, _, _, cx| {
                        if let Err(error) = reveal_path(&this.path) {
                            tracing::error!(%error, "reveal capture from toast");
                        }
                        close(cx);
                    }),
                ),
            )
            .child(
                controls::action_button("toast-copy", t("Copy"), false)
                    .on_click(cx.listener(|this, _, _, _| copy_capture(&this.path))),
            );
        div()
            .id("toast")
            .size_full()
            .flex()
            .items_center()
            .gap(theme::u(PAD))
            .p(theme::u(PAD))
            .rounded(theme::u(theme::RADIUS))
            .bg(theme::bg_body())
            .border(theme::u(theme::BORDER))
            .border_color(theme::border_card())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hovered = *hovered;
                cx.notify();
            }))
            .child(thumb)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::u(4.0))
                    .child(
                        div()
                            .text_size(theme::u(theme::TEXT_SECONDARY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_primary())
                            .child(self.title),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::u(theme::TEXT_SECONDARY))
                            .text_color(theme::text_secondary())
                            .child(name),
                    )
                    .child(actions),
            )
    }
}

/// The toast for Copy text: no file, just what landed on the clipboard, and
/// an Open button when the QR payload is a link.
#[derive(Default)]
struct MessageSlot(Option<WindowHandle<MessageToast>>);

impl gpui::Global for MessageSlot {}

const MESSAGE_HEIGHT: f32 = 56.0;

pub fn show_message(cx: &mut App, title: String, url: Option<String>) -> anyhow::Result<()> {
    close(cx);
    close_message(cx);
    let region = cx.try_global::<Slot>().and_then(|slot| slot.region.clone());
    let (work, scale) =
        work_area(region.as_ref()).ok_or_else(|| anyhow::anyhow!("no monitor for the toast"))?;
    let width = theme::scaled(WIDTH) * scale;
    let height = theme::scaled(MESSAGE_HEIGHT) * scale;
    let margin = theme::scaled(MARGIN) * scale;
    let x = work.x as f32 + work.width as f32 - width - margin;
    let y = work.y as f32 + work.height as f32 - height - margin;
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(x / scale), px(y / scale)),
                size: size(theme::u(WIDTH), theme::u(MESSAGE_HEIGHT)),
            })),
            titlebar: None,
            focus: false,
            show: crate::platform::OPEN_SHOWN,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("com.inspire.rapidcap.toast".into()),
            ..Default::default()
        },
        |_window, cx| cx.new(|cx| MessageToast::new(cx, title, url)),
    )?;
    if let Some(hwnd) = handle.update(cx, |_, window, _| hwnd(window))? {
        set_no_activate(hwnd);
        crate::platform::show_placed(
            cx,
            hwnd,
            (
                x.round() as i32,
                y.round() as i32,
                width.round() as i32,
                height.round() as i32,
            ),
            false,
        );
        exclude_from_capture(hwnd);
    }
    cx.set_global(MessageSlot(Some(handle)));
    Ok(())
}

fn close_message(cx: &mut App) {
    if let Some(handle) = cx.try_global::<MessageSlot>().and_then(|slot| slot.0) {
        cx.set_global(MessageSlot(None));
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

pub struct MessageToast {
    title: SharedString,
    url: Option<String>,
    hovered: bool,
    _timer: gpui::Task<()>,
}

impl MessageToast {
    fn new(cx: &mut Context<Self>, title: String, url: Option<String>) -> Self {
        let timer = cx.spawn(async move |this, cx| {
            let mut left = LIFETIME;
            while !left.is_zero() {
                cx.background_executor().timer(TICK).await;
                let Ok(hovered) = this.update(cx, |this, _| this.hovered) else {
                    return;
                };
                if !hovered {
                    left = left.saturating_sub(TICK);
                }
            }
            cx.update(close_message);
        });
        Self {
            title: title.into(),
            url,
            hovered: false,
            _timer: timer,
        }
    }
}

impl Render for MessageToast {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("message-toast")
            .size_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(theme::u(PAD))
            .px(theme::u(PAD * 2.0))
            .rounded(theme::u(theme::RADIUS))
            .bg(theme::bg_body())
            .border(theme::u(theme::BORDER))
            .border_color(theme::border_card())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hovered = *hovered;
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::u(theme::TEXT_SECONDARY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_primary())
                    .child(self.title.clone()),
            )
            .children(self.url.as_ref().map(|_| {
                controls::action_button("message-toast-open", t("Open"), false).on_click(
                    cx.listener(|this, _, _, cx| {
                        if let Some(url) = &this.url {
                            cx.open_url(url);
                        }
                        close_message(cx);
                    }),
                )
            }))
    }
}
