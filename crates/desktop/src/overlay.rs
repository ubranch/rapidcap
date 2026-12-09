use std::sync::Arc;
use std::time::Instant;

use gpui::{
    Animation, AnimationExt, App, AppContext as _, Bounds, ClipboardItem, Context, CursorStyle,
    Entity, FocusHandle, KeyBinding, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, Pixels, Point, Render, RenderImage, Role, StyledImage as _,
    Subscription, Task, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, actions, div, img, point, prelude::*, px, size,
};
use rapidcap_capture::{
    CaptureCommand, CaptureKind, CaptureState, CaptureTarget, DEFAULT_THRESHOLD, FrozenScreen,
    PhysicalRegion, distance_label, hold_frozen, measure_edges, release_frozen, size_label,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::{
    controller::AppController,
    i18n::t,
    icons::Icon,
    motion,
    platform::{
        exclude_from_capture, monitor_containing, monitor_under_cursor, outside_update,
        place_window, remembered_region, virtual_screen,
        window_rects::{self, WindowRect},
    },
    theme,
};

actions!(
    rapidcap_overlay,
    [
        CancelSelection,
        ConfirmSelection,
        CaptureMonitor,
        NudgeLeft,
        NudgeRight,
        NudgeUp,
        NudgeDown,
        JumpLeft,
        JumpRight,
        JumpUp,
        JumpDown,
        CopyHex,
    ]
);

/// The desktop as it was when the overlay opened: the pixels the magnifier
/// reads, and the same grab as a texture behind the scrim.
struct Frozen {
    screen: Arc<FrozenScreen>,
    image: Arc<RenderImage>,
}

pub struct RegionOverlay {
    controller: Entity<AppController>,
    kind: CaptureKind,
    /// The whole virtual screen, not one display. Every coordinate below is
    /// measured from its top-left, which on a monitor left of the primary one
    /// is a negative number.
    monitor: PhysicalRegion,
    start: Option<Point<Pixels>>,
    current: Option<Point<Pixels>>,
    /// Where the crosshair is: the mouse, or where the arrow keys moved it.
    pointer: Option<Point<Pixels>>,
    /// The arrow keys moved the drag's free corner after the last mouse move,
    /// so a release without travel keeps that corner.
    nudged: bool,
    /// Space held during a drag: the pointer position the whole rectangle
    /// last moved from, so the drag carries it instead of resizing it.
    moving_from: Option<Point<Pixels>>,
    hovered: Option<CaptureTarget>,
    frozen: Option<Frozen>,
    /// Top-level windows when the overlay opened, top-most first.
    windows: Vec<WindowRect>,
    focus_handle: FocusHandle,
    _selection_ended: Subscription,
    /// Set once the overlay has started closing, so the cancel/commit path
    /// and the state observer cannot both close it.
    closing: bool,
    /// When `open_region_overlay` began; taken by the first render.
    opened: Option<Instant>,
}

/// One ruler reading, physical virtual-screen pixels.
struct Measured {
    /// The crosshair (lines) or the drag start (box): picks the display.
    at: (i32, i32),
    /// Top-left and one-past bottom-right.
    min: (i32, i32),
    max: (i32, i32),
    size: (u32, u32),
    /// Hover lines rather than a dragged box.
    lines: bool,
}

impl RegionOverlay {
    /// What the ruler measures right now, in virtual-screen physical pixels:
    /// the dragged box, else the same-coloured run through the crosshair.
    fn measure(&self, window: &Window) -> Option<Measured> {
        let scale_factor = window.scale_factor();
        if let Some((start, current)) = self.start.zip(self.current) {
            let a = physical_point(start, &self.monitor, scale_factor);
            let b = physical_point(current, &self.monitor, scale_factor);
            return Some(Measured {
                at: a,
                min: (a.0.min(b.0), a.1.min(b.1)),
                max: (a.0.max(b.0), a.1.max(b.1)),
                size: (a.0.abs_diff(b.0), a.1.abs_diff(b.1)),
                lines: false,
            });
        }
        let frozen = self.frozen.as_ref()?;
        let (x, y) = physical_point(self.pointer_or_mouse(window), &self.monitor, scale_factor);
        let grid = frozen.screen.grid();
        let (bx, by) = (frozen.screen.bounds.x, frozen.screen.bounds.y);
        let lx = u32::try_from(x - bx).ok()?;
        let ly = u32::try_from(y - by).ok()?;
        let edges = measure_edges(&grid, lx, ly, DEFAULT_THRESHOLD, window.modifiers().shift)?;
        // Lines run edge to edge, one pixel past the last matching one.
        Some(Measured {
            at: (x, y),
            min: (bx + edges.left as i32, by + edges.top as i32),
            max: (bx + edges.right as i32 + 1, by + edges.bottom as i32 + 1),
            size: (edges.width(), edges.height()),
            lines: true,
        })
    }

    /// Ruler mode: the box or the lines through the crosshair, with labels
    /// clamped to the display under them.
    fn measure_layer(
        &mut self,
        window: &Window,
        scale_factor: f32,
        viewport: gpui::Size<Pixels>,
    ) -> Vec<gpui::AnyElement> {
        let mut layer = Vec::new();
        let to_logical = |(x, y): (i32, i32)| {
            point(
                px((x - self.monitor.x) as f32 / scale_factor),
                px((y - self.monitor.y) as f32 / scale_factor),
            )
        };
        if let Some(m) = self.measure(window) {
            let screen = self.local_display(m.at, scale_factor, viewport);
            let (w, h) = m.size;
            let gap = theme::u(MEASURE_LABEL_GAP);
            if m.lines {
                let at = to_logical(m.at);
                let (left, right) = (to_logical((m.min.0, m.at.1)), to_logical((m.max.0, m.at.1)));
                let (top, bottom) = (to_logical((m.at.0, m.min.1)), to_logical((m.at.0, m.max.1)));
                layer.extend(ruler_line(left, right));
                layer.extend(ruler_line(top, bottom));
                // Off the cursor: width above-right of it, height below-right.
                let above = point(at.x + gap, at.y - gap - theme::u(MEASURE_PILL_H));
                let below = point(at.x + gap, at.y + gap);
                layer.push(ruler_label(distance_label(w), above, screen).into_any_element());
                layer.push(ruler_label(distance_label(h), below, screen).into_any_element());
            } else {
                let rect = Bounds::from_corners(to_logical(m.min), to_logical(m.max));
                layer.push(ruler_box(rect).into_any_element());
                let under = point(rect.origin.x, rect.bottom() + gap);
                layer.push(ruler_label(size_label(w, h), under, screen).into_any_element());
            }
        }
        layer.push(
            hint_line(t(
                "Hover to measure · drag for a box · Shift outer · C copy · Esc close",
            ))
            .into_any_element(),
        );
        layer
    }

    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        controller: Entity<AppController>,
        kind: CaptureKind,
        monitor: PhysicalRegion,
        frozen: Option<Frozen>,
        windows: Vec<WindowRect>,
    ) -> Self {
        window.set_window_title(t("RapidCap Selection"));
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        // Closed any way but a confirmed pick - Esc in the main panel, a
        // state change - the held grab must not feed a later screenshot.
        // A confirmed pick has handed it to the capture already.
        cx.on_release(|this, cx| {
            if this.controller.read(cx).target().is_none() {
                release_frozen();
            }
        })
        .detach();
        // Any way the selection ends - a cancel, a target picked elsewhere -
        // the overlay goes with it, or it lingers over the screen.
        let selection_ended = cx.observe_in(&controller, window, |this, controller, window, cx| {
            if !matches!(controller.read(cx).state(), CaptureState::Selecting(_)) {
                this.close(window, cx);
            }
        });
        Self {
            controller,
            kind,
            monitor,
            start: None,
            current: None,
            pointer: None,
            nudged: false,
            moving_from: None,
            hovered: None,
            frozen,
            windows,
            focus_handle,
            _selection_ended: selection_ended,
            closing: false,
            opened: None,
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A press can leave the PopUp window without keyboard focus, and C
        // then reaches nothing; take it back on every press.
        self.focus_handle.focus(window, cx);
        self.start = Some(event.position);
        self.current = Some(event.position);
        self.pointer = Some(event.position);
        self.nudged = false;
        self.moving_from = None;
        // The arrows may have moved the crosshair off the window the cursor
        // last hovered; the press picks the window under the press.
        self.update_hovered(event.position, window);
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(start), Some(current), Some(from)) =
            (self.start, self.current, self.moving_from)
            && event.dragging()
        {
            // Clamped so the whole rectangle stays on the virtual screen:
            // a crop past its edge would come out smaller than drawn.
            let viewport = window.viewport_size();
            let clamp = |delta: Pixels, low: Pixels, high: Pixels, limit: Pixels| {
                delta.max(-low).min(limit - high)
            };
            let raw = event.position - from;
            let delta = point(
                clamp(
                    raw.x,
                    start.x.min(current.x),
                    start.x.max(current.x),
                    viewport.width,
                ),
                clamp(
                    raw.y,
                    start.y.min(current.y),
                    start.y.max(current.y),
                    viewport.height,
                ),
            );
            self.start = Some(start + delta);
            self.current = Some(current + delta);
            self.pointer = Some(event.position);
            self.moving_from = Some(from + delta);
        } else if let Some(start) = self.start
            && event.dragging()
        {
            let end = drag_end(start, event.position, event.modifiers);
            self.current = Some(end);
            self.pointer = Some(end);
            self.nudged = false;
        } else {
            self.pointer = Some(event.position);
            self.update_hovered(event.position, window);
        }
        cx.notify();
    }

    /// The top-most snapshot window under the pointer, clipped to its display;
    /// the whole display when no window is there.
    fn update_hovered(&mut self, position: Point<Pixels>, window: &Window) {
        let at = physical_point(position, &self.monitor, window.scale_factor());
        let display = monitor_containing(&PhysicalRegion {
            x: at.0,
            y: at.1,
            width: 0,
            height: 0,
        })
        .ok()
        .map(|(_, display)| display);
        let hit = window_rects::topmost_at(&self.windows, at).cloned();
        // macOS lists no windows up front; it hit-tests the live window list.
        #[cfg(target_os = "macos")]
        let hit = hit.or_else(|| match crate::platform::window_target_at(at).ok()? {
            CaptureTarget::Window {
                hwnd,
                region,
                process_name,
            } => Some(WindowRect {
                hwnd,
                region,
                process_name,
            }),
            CaptureTarget::Region(_) => None,
        });
        self.hovered = match (hit, display) {
            (Some(hit), Some(display)) => {
                window_rects::clip(&hit.region, &display).map(|region| CaptureTarget::Window {
                    hwnd: hit.hwnd,
                    region,
                    process_name: hit.process_name,
                })
            }
            (Some(hit), None) => Some(CaptureTarget::Window {
                hwnd: hit.hwnd,
                region: hit.region,
                process_name: hit.process_name,
            }),
            (None, display) => display.map(CaptureTarget::Region),
        };
    }

    /// The display holding `at`, in this overlay's logical pixels; the whole
    /// overlay when no display claims it.
    fn local_display(
        &self,
        at: (i32, i32),
        scale_factor: f32,
        viewport: gpui::Size<Pixels>,
    ) -> Bounds<Pixels> {
        match monitor_containing(&PhysicalRegion {
            x: at.0,
            y: at.1,
            width: 0,
            height: 0,
        }) {
            Ok((_, display)) => Bounds::new(
                point(
                    px((display.x - self.monitor.x) as f32 / scale_factor),
                    px((display.y - self.monitor.y) as f32 / scale_factor),
                ),
                gpui::size(
                    px(display.width as f32 / scale_factor),
                    px(display.height as f32 / scale_factor),
                ),
            ),
            Err(_) => Bounds::new(point(px(0.0), px(0.0)), viewport),
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.start else {
            return;
        };
        if self.kind == CaptureKind::Measure {
            // The box stays up to read and copy; a click without travel
            // clears it and goes back to hover measuring.
            if self.current == Some(start) {
                self.start = None;
                self.current = None;
            }
            cx.notify();
            return;
        }
        let end = match self.current {
            Some(current) if self.nudged => current,
            _ => drag_end(start, event.position, event.modifiers),
        };
        self.finish(start, end, window, cx);
    }

    fn finish(
        &mut self,
        start: Point<Pixels>,
        end: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scale_factor = window.scale_factor();
        let Some(target) = selected_target(
            self.kind,
            physical_point(start, &self.monitor, scale_factor),
            physical_point(end, &self.monitor, scale_factor),
            self.hovered.as_ref(),
        ) else {
            self.start = None;
            self.current = None;
            cx.notify();
            return;
        };
        self.commit(target, window, cx);
    }

    fn commit(&mut self, target: CaptureTarget, window: &mut Window, cx: &mut Context<Self>) {
        // A drawn area is what "Repeat area" shoots next time.
        if self.kind == CaptureKind::RegionScreenshot
            && let CaptureTarget::Region(region) = &target
            && let Some(last) = remembered_region(region)
        {
            self.controller.update(cx, |controller, cx| {
                controller.edit_settings(|settings| settings.last_region = Some(last), cx)
            });
        }
        if let Some(frozen) = &self.frozen
            && matches!(
                self.kind,
                CaptureKind::RegionScreenshot
                    | CaptureKind::ActiveWindowScreenshot
                    | CaptureKind::Text
                    | CaptureKind::Pin
            )
        {
            hold_frozen(frozen.screen.clone());
        }
        self.controller
            .update(cx, |controller, cx| controller.set_target(target, cx));
        self.close(window, cx);
    }

    fn cancel(&mut self, _: &CancelSelection, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_now(window, cx);
    }

    fn cancel_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        release_frozen();
        let _ = self.controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::Cancel, cx)
        });
        self.close(window, cx);
    }

    /// Close once, whoever asks first: the cancel/commit path and the state
    /// observer can both ask, and a second removal is GPUI's "window not found".
    fn close(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.closing, true) {
            return;
        }
        window.remove_window();
    }

    fn pointer_or_mouse(&self, window: &Window) -> Point<Pixels> {
        self.pointer.unwrap_or_else(|| window.mouse_position())
    }

    /// Enter: the drag in progress, else the whole display under the crosshair.
    fn confirm(&mut self, _: &ConfirmSelection, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind == CaptureKind::Measure {
            return;
        }
        match (self.start, self.current) {
            (Some(start), Some(end)) => self.finish(start, end, window, cx),
            _ => self.capture_monitor(&CaptureMonitor, window, cx),
        }
    }

    /// Space: the whole monitor under the crosshair. Held during a drag it
    /// moves the whole rectangle instead, until it is released.
    fn capture_monitor(&mut self, _: &CaptureMonitor, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind == CaptureKind::Measure {
            return;
        }
        if self.start.is_some() {
            if self.moving_from.is_none() {
                self.moving_from = Some(window.mouse_position());
            }
            return;
        }
        let (x, y) = physical_point(
            self.pointer_or_mouse(window),
            &self.monitor,
            window.scale_factor(),
        );
        match monitor_containing(&PhysicalRegion {
            x,
            y,
            width: 0,
            height: 0,
        }) {
            Ok((_, region)) => self.commit(CaptureTarget::Region(region), window, cx),
            Err(error) => tracing::warn!(%error, "no monitor under the selection crosshair"),
        }
    }

    /// C: the colour under the crosshair, as `#RRGGBB`, on the clipboard.
    /// In the ruler: `W x H` of the box, or of the hovered lines.
    fn copy_hex(&mut self, _: &CopyHex, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind == CaptureKind::Measure {
            self.copy_measure(window, cx);
            return;
        }
        let (x, y) = physical_point(
            self.pointer_or_mouse(window),
            &self.monitor,
            window.scale_factor(),
        );
        if let Some(hex) = self.frozen.as_ref().and_then(|f| f.screen.hex_at(x, y)) {
            cx.write_to_clipboard(ClipboardItem::new_string(hex));
        }
    }

    /// Ruler copy: `W x H` of the box or the hovered lines, measured at key
    /// time, through the app's own Win32 clipboard writer (the one Copy text
    /// uses) rather than GPUI's.
    fn copy_measure(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(measured) = self.measure(window) else {
            tracing::warn!("measure copy: nothing measured under the pointer");
            return;
        };
        let (w, h) = measured.size;
        if w == 0 && h == 0 {
            tracing::warn!("measure copy: empty measurement");
            return;
        }
        let text = size_label(w, h);
        // Measured here; written off the UI thread, since OpenClipboard can
        // wait on whichever app holds the clipboard.
        cx.background_spawn(async move {
            match rapidcap_capture::write_clipboard_text(&text) {
                Ok(()) => tracing::info!("measure copied {text}"),
                Err(error) => tracing::warn!(%error, "measure copy: clipboard write failed"),
            }
        })
        .detach();
    }

    /// Arrows: one physical pixel; Shift: ten. Moves the drag's free corner
    /// while dragging, the crosshair otherwise.
    fn nudge(&mut self, dx: f32, dy: f32, window: &mut Window, cx: &mut Context<Self>) {
        let scale_factor = window.scale_factor();
        let step =
            |at: Point<Pixels>| point(at.x + px(dx / scale_factor), at.y + px(dy / scale_factor));
        if let Some(current) = self.current {
            let moved = step(current);
            self.current = Some(moved);
            self.pointer = Some(moved);
            self.nudged = true;
        } else {
            let moved = step(self.pointer_or_mouse(window));
            self.pointer = Some(moved);
            self.update_hovered(moved, window);
        }
        cx.notify();
    }
}

/// The drag's free corner; Shift squares it on the longer side.
fn drag_end(start: Point<Pixels>, end: Point<Pixels>, modifiers: Modifiers) -> Point<Pixels> {
    if !modifiers.shift {
        return end;
    }
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let side = dx.abs().max(dy.abs());
    let signed = |delta: Pixels| if delta < px(0.0) { -side } else { side };
    point(start.x + signed(dx), start.y + signed(dy))
}

impl Render for RegionOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(opened) = self.opened.take() {
            let first_render_ms = opened.elapsed().as_secs_f64() * 1000.0;
            window.on_next_frame(move |_, _| {
                tracing::info!(
                    first_render_ms,
                    next_frame_ms = opened.elapsed().as_secs_f64() * 1000.0,
                    "overlay first frame"
                );
            });
        }
        // Read live rather than cached: the overlay spans every display, so
        // Windows hands it the DPI of whichever one holds most of it, and that
        // arrives as a `WM_DPICHANGED` after the window is already up.
        let scale_factor = window.scale_factor();
        let viewport = window.viewport_size();
        let mut root = theme::ui_text(
            div()
                .id("region-overlay")
                .key_context("RapidCapOverlay")
                .track_focus(&self.focus_handle)
                .on_action(cx.listener(Self::cancel))
                .on_action(cx.listener(Self::confirm))
                .on_action(cx.listener(Self::capture_monitor))
                .on_action(cx.listener(Self::copy_hex))
                // The ruler's C also straight from the key: a synthetic or
                // scancode-less press can carry only `key_char`, which the
                // "c" binding does not match.
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    let is_c = key.key.eq_ignore_ascii_case("c")
                        || key
                            .key_char
                            .as_deref()
                            .is_some_and(|c| c.eq_ignore_ascii_case("c"));
                    let m = key.modifiers;
                    if this.kind == CaptureKind::Measure
                        && is_c
                        && !(m.control || m.alt || m.platform)
                    {
                        tracing::info!(key = %key.key, "measure copy key");
                        this.copy_measure(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .on_modifiers_changed(cx.listener(
                    |this, _: &gpui::ModifiersChangedEvent, _, cx| {
                        // Shift flips inner/outer edges with the pointer still.
                        if this.kind == CaptureKind::Measure {
                            cx.notify();
                        }
                    },
                ))
                .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, cx| {
                    if event.keystroke.key == "space" && this.moving_from.take().is_some() {
                        cx.notify();
                    }
                }))
                .on_action(cx.listener(|this, _: &NudgeLeft, w, cx| this.nudge(-1.0, 0.0, w, cx)))
                .on_action(cx.listener(|this, _: &NudgeRight, w, cx| this.nudge(1.0, 0.0, w, cx)))
                .on_action(cx.listener(|this, _: &NudgeUp, w, cx| this.nudge(0.0, -1.0, w, cx)))
                .on_action(cx.listener(|this, _: &NudgeDown, w, cx| this.nudge(0.0, 1.0, w, cx)))
                .on_action(cx.listener(|this, _: &JumpLeft, w, cx| this.nudge(-10.0, 0.0, w, cx)))
                .on_action(cx.listener(|this, _: &JumpRight, w, cx| this.nudge(10.0, 0.0, w, cx)))
                .on_action(cx.listener(|this, _: &JumpUp, w, cx| this.nudge(0.0, -10.0, w, cx)))
                .on_action(cx.listener(|this, _: &JumpDown, w, cx| this.nudge(0.0, 10.0, w, cx)))
                .relative()
                .size_full()
                .cursor(CursorStyle::Crosshair)
                .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| this.cancel_now(window, cx)),
                )
                .on_mouse_move(cx.listener(Self::mouse_move))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up)),
        );

        if let Some(frozen) = &self.frozen {
            root = root.child(
                img(frozen.image.clone())
                    .absolute()
                    .left_0()
                    .top_0()
                    .size_full()
                    .object_fit(ObjectFit::Fill),
            );
        }
        if self.kind == CaptureKind::Measure {
            return root.children(self.measure_layer(window, scale_factor, viewport));
        }

        // A press with no travel is a window pick, not a region. Ask the same
        // question the mouse-up will ask, so pressing on a window keeps its
        // outline instead of swapping it for a 0 x 0 rect that would never
        // become the selection anyway.
        let drag = self.start.zip(self.current).filter(|(start, current)| {
            is_region_drag(
                self.kind,
                physical_point(*start, &self.monitor, scale_factor),
                physical_point(*current, &self.monitor, scale_factor),
            )
        });
        let drag_size = drag.map(|(start, current)| {
            format!(
                "{} × {}",
                ((start.x - current.x).abs().as_f32() * scale_factor).round() as u32,
                ((start.y - current.y).abs().as_f32() * scale_factor).round() as u32
            )
        });

        let hole = if let Some((start, current)) = drag {
            let left = start.x.min(current.x);
            let top = start.y.min(current.y);
            let width = (start.x - current.x).abs();
            let height = (start.y - current.y).abs();
            Some((
                Bounds::new(point(left, top), gpui::size(width, height)),
                drag_size.unwrap_or_default(),
            ))
        } else if let Some(target) = &self.hovered {
            let (region, label) = match target {
                CaptureTarget::Window {
                    region,
                    process_name,
                    ..
                } if !process_name.is_empty() => (
                    region,
                    format!("{process_name} · {} × {}", region.width, region.height),
                ),
                CaptureTarget::Window { region, .. } | CaptureTarget::Region(region) => {
                    (region, format!("{} × {}", region.width, region.height))
                }
            };
            Some((
                Bounds::new(
                    point(
                        px((region.x - self.monitor.x) as f32 / scale_factor),
                        px((region.y - self.monitor.y) as f32 / scale_factor),
                    ),
                    gpui::size(
                        px(region.width as f32 / scale_factor),
                        px(region.height as f32 / scale_factor),
                    ),
                ),
                label,
            ))
        } else {
            None
        };

        match hole {
            Some((rect, badge)) => {
                let centre = physical_point(rect.center(), &self.monitor, scale_factor);
                let screen = self.local_display(centre, scale_factor, viewport);
                root = root
                    .child(scrim_with_hole(rect, viewport))
                    .child(selection_edge(rect))
                    .child(size_badge(rect, badge, screen));
            }
            None => {
                root = root.child(div().absolute().size_full().bg(overlay_scrim()));
            }
        }

        let pointer = self.pointer_or_mouse(window);
        let (x, y) = physical_point(pointer, &self.monitor, scale_factor);
        root = root.children(crosshair(pointer, viewport));
        // Window pick has no pixel to aim at: no loupe there.
        if let Some(frozen) = &self.frozen
            && self.kind != CaptureKind::ActiveWindowScreenshot
        {
            // The size has its own badge under the selection; the magnifier
            // keeps the cursor position and colour, so the two never say the
            // same thing. Coordinates are the display's own pixels.
            let (left, top) = monitor_containing(&PhysicalRegion {
                x,
                y,
                width: 0,
                height: 0,
            })
            .map(|(_, display)| (display.x, display.y))
            .unwrap_or((self.monitor.x, self.monitor.y));
            let hex = frozen.screen.hex_at(x, y).unwrap_or_default();
            let readout = format!("{}, {}  {hex}", x - left, y - top);
            let screen = self.local_display((x, y), scale_factor, viewport);
            root = root.child(magnifier(&frozen.screen, (x, y), pointer, screen, readout));
        }

        root.child(hint_line(
            if self.kind == CaptureKind::ActiveWindowScreenshot {
                t("Click a window to capture it · Esc to cancel")
            } else {
                t("Enter to capture · Esc to cancel")
            },
        ))
    }
}

/// Full-screen 1px crosshair: white 60% on a 1px black 30% shadow.
fn crosshair(at: Point<Pixels>, viewport: gpui::Size<Pixels>) -> [gpui::Div; 4] {
    let line = |shadow: bool, horizontal: bool| {
        let offset = if shadow { px(1.0) } else { px(0.0) };
        let color = if shadow {
            gpui::rgba(0x0000004d)
        } else {
            gpui::rgba(0xffffff99)
        };
        let base = div().absolute().bg(color);
        if horizontal {
            base.left_0()
                .top(at.y.floor() + offset)
                .w(viewport.width)
                .h(px(1.0))
        } else {
            base.top_0()
                .left(at.x.floor() + offset)
                .h(viewport.height)
                .w(px(1.0))
        }
    };
    [
        line(true, true),
        line(true, false),
        line(false, true),
        line(false, false),
    ]
}

/// Source pixels on each side of the magnifier: 15 x 15 around the cursor.
const LOUPE_PIXELS: i32 = 15;
/// Each source pixel drawn this many logical pixels wide: 15 x 8 = 120.
const LOUPE_ZOOM: f32 = 8.0;
/// Gap between the cursor and the magnifier.
const LOUPE_GAP: f32 = 20.0;
/// Room under the magnifier for its readout.
const LOUPE_READOUT: f32 = 28.0;

/// Where the magnifier's top-left goes: below-right of the cursor, flipped to
/// the other side of it on an axis where it would run off the cursor's display.
fn loupe_origin(at: Point<Pixels>, screen: Bounds<Pixels>) -> Point<Pixels> {
    let side = px(LOUPE_PIXELS as f32 * LOUPE_ZOOM);
    let gap = px(LOUPE_GAP);
    let height = side + px(LOUPE_READOUT);
    let x = if at.x + gap + side > screen.right() {
        at.x - gap - side
    } else {
        at.x + gap
    };
    let y = if at.y + gap + height > screen.bottom() {
        at.y - gap - height
    } else {
        at.y + gap
    };
    point(x, y)
}

/// 15 x 15 source pixels around `source` at 8x, a faint pixel grid, the centre
/// pixel outlined, and the readout under it.
fn magnifier(
    screen: &FrozenScreen,
    source: (i32, i32),
    at: Point<Pixels>,
    display: Bounds<Pixels>,
    readout: String,
) -> gpui::Div {
    let cell = px(LOUPE_ZOOM);
    let side = px(LOUPE_PIXELS as f32 * LOUPE_ZOOM);
    let half = LOUPE_PIXELS / 2;
    let origin = loupe_origin(at, display);
    let mut grid = div().flex().flex_wrap().w(side).h(side);
    for row in -half..=half {
        for column in -half..=half {
            let [b, g, r, _] = screen
                .pixel(source.0 + column, source.1 + row)
                .unwrap_or([0, 0, 0, 255]);
            grid = grid.child(
                div()
                    .size(cell)
                    .bg(gpui::rgb(u32::from_be_bytes([0, r, g, b])))
                    .border_r_1()
                    .border_b_1()
                    .border_color(gpui::rgba(0xffffff26)),
            );
        }
    }
    let centre = div()
        .absolute()
        .left(cell * half as f32 - px(1.0))
        .top(cell * half as f32 - px(1.0))
        .size(cell + px(2.0))
        .border_1()
        .border_color(gpui::black())
        .child(div().size_full().border_1().border_color(gpui::white()));
    div()
        .absolute()
        .left(origin.x)
        .top(origin.y)
        .flex()
        .flex_col()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .relative()
                .size(side + px(2.0))
                .border_1()
                .border_color(gpui::rgba(0xffffff99))
                .bg(gpui::black())
                .child(grid)
                .child(centre),
        )
        .child(
            float_label(readout)
                .px(px(8.0))
                .py(px(3.0))
                .font_features(theme::tabular()),
        )
}

/// How long the recording bar waits, pointer away, before it fades.
const HUD_FADE_AFTER: std::time::Duration = std::time::Duration::from_secs(3);

/// HUD button glyph. The Mac draws 9.5; GPUI snaps icon sizes to whole pixels.
const HUD_ICON: f32 = 10.0;
/// A HUD button that is present but cannot be pressed yet.
const HUD_DISABLED_OPACITY: f32 = 0.4;
/// HUD buttons are 28 square inside the 34 pill.
const HUD_BUTTON: f32 = 28.0;
/// Status plus four buttons: `● 00:12 | Pause | Restart | Delete | Stop`.
const HUD_PILL_W: f32 = 248.0;
/// A first click on Restart or Delete arms it; a second one inside this
/// window confirms. A popover does not fit the HUD's letterbox window.
const HUD_CONFIRM_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// The two HUD buttons that throw the take away, and so ask twice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HudAction {
    Restart,
    Delete,
}

impl HudAction {
    fn command(self) -> CaptureCommand {
        match self {
            Self::Restart => CaptureCommand::Restart,
            Self::Delete => CaptureCommand::Discard,
        }
    }

    /// What the status well asks while the button is armed.
    fn question(self) -> &'static str {
        match self {
            Self::Restart => t("Restart?"),
            Self::Delete => t("Delete?"),
        }
    }
}

/// The Mac's selection scrim: black 42%.
fn overlay_scrim() -> gpui::Hsla {
    gpui::rgba(0x0000006b).into()
}

/// Corner radius of the clear selection hole.
const HOLE_RADIUS: f32 = 10.0;
/// The accent edge around the hole, drawn just outside it.
const HOLE_EDGE: f32 = 2.0;

/// The scrim with the selection cut out of it.
///
/// GPUI cannot subtract shapes, but it draws a border's inner corner at the
/// outer radius minus the border width. So one box, grown past every screen
/// edge by a border as wide as the screen, leaves exactly a rounded-10 hole
/// where the selection is - nothing painted inside it.
fn scrim_with_hole(rect: Bounds<Pixels>, viewport: gpui::Size<Pixels>) -> gpui::Div {
    let spread = viewport.width.max(viewport.height);
    div()
        .absolute()
        .left(rect.origin.x - spread)
        .top(rect.origin.y - spread)
        .w(rect.size.width + spread * 2.0)
        .h(rect.size.height + spread * 2.0)
        .border(spread)
        .border_color(overlay_scrim())
        .rounded(spread + theme::u(HOLE_RADIUS))
}

/// 2px accent ring hugging the hole, so its inner edge meets the hole's curve.
fn selection_edge(rect: Bounds<Pixels>) -> gpui::Div {
    let edge = theme::u(HOLE_EDGE);
    div()
        .absolute()
        .left(rect.origin.x - edge)
        .top(rect.origin.y - edge)
        .w(rect.size.width + edge * 2.0)
        .h(rect.size.height + edge * 2.0)
        .border(edge)
        .border_color(theme::accent())
        .rounded(theme::u(HOLE_RADIUS + HOLE_EDGE))
}

/// One look for both overlay labels: 12 medium white on black 60%, a capsule
/// with no border, as the Mac draws them.
fn float_label(text: String) -> gpui::Div {
    div()
        .flex_none()
        .rounded(theme::u(theme::RADIUS_PILL))
        .bg(gpui::rgba(0x00000099))
        .text_color(gpui::white())
        .text_size(theme::u(theme::TEXT_SECONDARY))
        .font_weight(gpui::FontWeight::MEDIUM)
        .whitespace_nowrap()
        .child(text)
}

/// Size badge: centred under the selection, 18 below it; inside the
/// selection's bottom edge when that would run off the display.
fn size_badge(rect: Bounds<Pixels>, text: String, screen: Bounds<Pixels>) -> gpui::Div {
    let below = rect.bottom() + theme::u(18.0);
    let badge = div()
        .absolute()
        .left(rect.origin.x)
        .w(rect.size.width)
        .flex()
        .justify_center();
    let badge = if below + theme::u(BADGE_H) <= screen.bottom() {
        badge.top(below)
    } else {
        badge
            .top(rect.origin.y)
            .h(rect.size.height)
            .items_end()
            .pb(theme::u(18.0))
    };
    badge.child(
        float_label(text)
            .px(theme::u(10.0))
            .py(theme::u(4.0))
            .font_features(theme::tabular()),
    )
}

/// Ruler label gap from the line it names, in logical pixels.
const MEASURE_LABEL_GAP: f32 = 8.0;
/// Estimated ruler pill size for clamping: 11px mono runs about 7px a glyph.
const MEASURE_GLYPH_W: f32 = 7.0;
const MEASURE_PILL_H: f32 = 19.0;
/// End tick length across a ruler line.
const MEASURE_TICK: f32 = 7.0;
/// Pill fill and edge: black 60% over mid-grey, made opaque; the edge keeps
/// it apart from black content.
const MEASURE_PILL_BG: u32 = 0x1c1c1c;
const MEASURE_PILL_EDGE: u32 = 0x5a5a5a;

/// Ruler label: a dark pill (8/3 padding, 11px mono) at `at` (its top-left),
/// pulled inside `screen`.
///
/// Opaque on purpose. A screen capture of this overlay showed every
/// translucent black fill (60% pill, 70% line outline) missing while opaque
/// fills drew, so the pill does not depend on alpha to be readable.
fn ruler_label(text: String, at: Point<Pixels>, screen: Bounds<Pixels>) -> gpui::Div {
    let size = gpui::size(
        theme::u(text.chars().count() as f32 * MEASURE_GLYPH_W + 16.0),
        theme::u(MEASURE_PILL_H),
    );
    let at = clamp_into(at, size, screen);
    div()
        .absolute()
        .left(at.x)
        .top(at.y)
        .flex_none()
        .rounded(theme::u(4.0))
        .bg(gpui::rgb(MEASURE_PILL_BG))
        .border_1()
        .border_color(gpui::rgb(MEASURE_PILL_EDGE))
        .px(theme::u(8.0))
        .py(theme::u(3.0))
        .text_color(gpui::white())
        .text_size(theme::u(11.0))
        .font_family(theme::MONO)
        .whitespace_nowrap()
        .child(text)
}

/// Top-left that keeps a `size` box fully inside `screen`.
fn clamp_into(
    at: Point<Pixels>,
    size: gpui::Size<Pixels>,
    screen: Bounds<Pixels>,
) -> Point<Pixels> {
    let x = at.x.min(screen.right() - size.width).max(screen.left());
    let y = at.y.min(screen.bottom() - size.height).max(screen.top());
    point(x, y)
}

/// A rectangle of `colour` between two overlay points.
fn bar(x: Pixels, y: Pixels, w: Pixels, h: Pixels, colour: gpui::Hsla) -> gpui::AnyElement {
    div()
        .absolute()
        .left(x)
        .top(y)
        .w(w)
        .h(h)
        .bg(colour)
        .into_any_element()
}

/// One-pixel accent line on one axis with a one-pixel dark outline and end
/// ticks, so it reads on light and dark content alike.
fn ruler_line(from: Point<Pixels>, to: Point<Pixels>) -> Vec<gpui::AnyElement> {
    let dark: gpui::Hsla = gpui::rgb(0x000000).into();
    let accent = theme::accent();
    let (one, three, tick) = (px(1.0), px(3.0), theme::u(MEASURE_TICK));
    let half = tick / 2.0;
    if from.y == to.y {
        let (y, len) = (from.y, to.x - from.x);
        vec![
            bar(from.x, y - one, len, three, dark),
            bar(from.x - one, y - half - one, three, tick + one * 2.0, dark),
            bar(
                to.x - one * 2.0,
                y - half - one,
                three,
                tick + one * 2.0,
                dark,
            ),
            bar(from.x, y, len, one, accent),
            bar(from.x, y - half, one, tick, accent),
            bar(to.x - one, y - half, one, tick, accent),
        ]
    } else {
        let (x, len) = (from.x, to.y - from.y);
        vec![
            bar(x - one, from.y, three, len, dark),
            bar(x - half - one, from.y - one, tick + one * 2.0, three, dark),
            bar(
                x - half - one,
                to.y - one * 2.0,
                tick + one * 2.0,
                three,
                dark,
            ),
            bar(x, from.y, one, len, accent),
            bar(x - half, from.y, tick, one, accent),
            bar(x - half, to.y - one, tick, one, accent),
        ]
    }
}

/// Measured box: a one-pixel accent outline with a dark outline both sides.
fn ruler_box(rect: Bounds<Pixels>) -> gpui::Div {
    let one = px(1.0);
    div()
        .absolute()
        .left(rect.origin.x - one)
        .top(rect.origin.y - one)
        .w(rect.size.width + one * 2.0)
        .h(rect.size.height + one * 2.0)
        .border_1()
        .border_color(gpui::rgba(0x000000b3))
        .child(
            div()
                .size_full()
                .border_1()
                .border_color(theme::accent())
                .child(
                    div()
                        .size_full()
                        .border_1()
                        .border_color(gpui::rgba(0x000000b3)),
                ),
        )
}

/// Room the size badge needs below its top edge: label text plus padding.
const BADGE_H: f32 = 26.0;

/// Hint: horizontally centred, near the bottom of the screen.
fn hint_line(text: &str) -> gpui::Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom(theme::u(48.0))
        .flex()
        .justify_center()
        .child(
            float_label(text.to_string())
                .px(theme::u(14.0))
                .py(theme::u(7.0)),
        )
}

pub fn overlay_key_bindings() -> Vec<KeyBinding> {
    let context = Some("RapidCapOverlay");
    vec![
        KeyBinding::new("escape", CancelSelection, context),
        KeyBinding::new("enter", ConfirmSelection, context),
        KeyBinding::new("space", CaptureMonitor, context),
        KeyBinding::new("c", CopyHex, context),
        // Shift held for outer edges must not block the copy.
        KeyBinding::new("shift-c", CopyHex, context),
        KeyBinding::new("left", NudgeLeft, context),
        KeyBinding::new("right", NudgeRight, context),
        KeyBinding::new("up", NudgeUp, context),
        KeyBinding::new("down", NudgeDown, context),
        KeyBinding::new("shift-left", JumpLeft, context),
        KeyBinding::new("shift-right", JumpRight, context),
        KeyBinding::new("shift-up", JumpUp, context),
        KeyBinding::new("shift-down", JumpDown, context),
    ]
}

/// Grab the desktop before the overlay covers it. `None` - and a live overlay
/// over a live screen, as before - when the grab fails. Call outside a GPUI
/// update: the hide and the re-show reach GPUI's window procedures.
fn freeze(monitor: &PhysicalRegion) -> Option<Frozen> {
    #[cfg(windows)]
    {
        // The panel's minimize is still queued, so it would be in the grab.
        let hidden = hide_for_freeze();
        let screen = grab(monitor, !hidden.is_empty());
        reminimize(&hidden);
        screen
    }
    #[cfg(not(windows))]
    {
        let _ = (monitor, Instant::now());
        None
    }
}

/// Visible RapidCap windows, hidden now rather than when the queued
/// `ShowWindowAsync` runs. Call from a foreground task, outside any GPUI
/// update: inside one, the messages `ShowWindow` sends to GPUI's window
/// procedure fail on the app borrow and the panel stays in the grab.
///
/// No `DwmFlush` after the hide: the GDI screen grab already leaves out a
/// window hidden this way (measured 2026-12-07: 6 of 6 full-monitor grabs
/// without the panel, same as with the flush), and the flush cost 7-21 ms.
#[cfg(windows)]
pub(crate) fn hide_for_freeze() -> Vec<isize> {
    use windows::{
        Win32::{
            Foundation::{HWND, LPARAM},
            System::Threading::GetCurrentThreadId,
            UI::WindowsAndMessaging::{
                EnumThreadWindows, GetWindowDisplayAffinity, IsIconic, IsWindowVisible, SW_HIDE,
                ShowWindow, WDA_EXCLUDEFROMCAPTURE,
            },
        },
        core::BOOL,
    };
    unsafe extern "system" fn visit(hwnd: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the `Vec` passed below, alive for the whole walk.
        let found = unsafe { &mut *(found.0 as *mut Vec<isize>) };
        let mut affinity = 0;
        // Windows excluded from capture - the selection overlay, the toast -
        // are not in the grab anyway; hiding them would only re-show them.
        let excluded = unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_ok()
            && affinity == WDA_EXCLUDEFROMCAPTURE.0;
        if !excluded && unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() } {
            found.push(hwnd.0 as isize);
        }
        true.into()
    }
    let mut hidden: Vec<isize> = Vec::new();
    // SAFETY: every GPUI window lives on this, the UI thread.
    let _ = unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(visit),
            LPARAM(&raw mut hidden as isize),
        )
    };
    let started = Instant::now();
    for &hwnd in &hidden {
        let hwnd = HWND(hwnd as *mut _);
        // A fading hide keeps the window in the composed desktop for a few
        // frames, and the grab below would catch it mid-fade.
        set_transitions(hwnd, false);
        // SAFETY: the window belongs to this process, on its UI thread.
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
    let hid = started.elapsed();
    tracing::info!(
        count = hidden.len(),
        hide_ms = hid.as_secs_f64() * 1000.0,
        "hid windows for the grab"
    );
    hidden
}

/// DWM's open, close, hide and minimize animations for one window.
#[cfg(windows)]
fn set_transitions(hwnd: windows::Win32::Foundation::HWND, on: bool) {
    use windows::{
        Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute},
        core::BOOL,
    };
    let disabled = BOOL::from(!on);
    // SAFETY: a BOOL-sized attribute, read from a live local.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&raw const disabled).cast(),
            size_of::<BOOL>() as u32,
        )
    };
}

/// Back to the state each window had: the panel to the minimized state the
/// caller asked for (a hidden panel is one `activate_window` cannot bring
/// back), every other window - Preview, Editor - shown as it was, unfocused.
#[cfg(windows)]
pub(crate) fn reminimize(hidden: &[isize]) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, SW_SHOWNA, ShowWindow},
    };
    let panel = crate::platform::panel_handle();
    for &handle in hidden {
        let hwnd = HWND(handle as *mut _);
        let show = if Some(handle) == panel {
            SW_SHOWMINNOACTIVE
        } else {
            SW_SHOWNA
        };
        // SAFETY: as in `hide_for_freeze`.
        let _ = unsafe { ShowWindow(hwnd, show) };
        set_transitions(hwnd, true);
    }
}

/// The overlay's texture, read by the capture crate as the frozen pixels.
#[cfg(windows)]
struct TextureBytes(Arc<RenderImage>);

#[cfg(windows)]
impl AsRef<[u8]> for TextureBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes(0).unwrap_or_default()
    }
}

#[cfg(windows)]
fn grab(monitor: &PhysicalRegion, hid_windows: bool) -> Option<Frozen> {
    let started = Instant::now();
    let frame = match rapidcap_capture::freeze_screen(monitor, hid_windows) {
        Ok(frame) => frame,
        Err(error) => {
            tracing::warn!(%error, "could not freeze the screen for the selection overlay");
            return None;
        }
    };
    let grabbed = started.elapsed();
    let (width, height, stride) = (frame.width, frame.height, frame.stride);
    // GPUI's `RenderImage` is BGRA already, so the bytes go in untouched -
    // moved, not copied: the texture and the frozen pixels are one buffer.
    let image = image::RgbaImage::from_raw(width, height, frame.bytes)?;
    let image = Arc::new(RenderImage::new(vec![image::Frame::new(image)]));
    let screen = FrozenScreen::shared(
        monitor.clone(),
        width,
        height,
        stride,
        Arc::new(TextureBytes(image.clone())),
    );
    tracing::info!(
        grab_ms = grabbed.as_millis() as u64,
        grab_path = rapidcap_capture::last_grab_path(),
        total_ms = started.elapsed().as_millis() as u64,
        width,
        height,
        "froze the screen for the selection overlay"
    );
    Some(Frozen {
        screen: Arc::new(screen),
        image,
    })
}

/// Close every selection overlay on screen.
pub(crate) fn close_region_overlays(cx: &mut App) {
    for handle in cx.windows() {
        if let Some(handle) = handle.downcast::<RegionOverlay>() {
            let _ = handle.update(cx, |view, window, cx| view.close(window, cx));
        }
    }
}

/// Open the selection overlay over a frozen screen. The grab and the window
/// calls run in a foreground task, outside the update that called this: the
/// hide, re-show and placement all send messages GPUI's window procedures
/// handle, which fails while the app is borrowed. The task ends once the
/// overlay is on screen, or with the reason it is not.
pub fn open_region_overlay(
    cx: &mut App,
    controller: Entity<AppController>,
) -> Task<anyhow::Result<()>> {
    let entered = Instant::now();
    let since_hotkey_ms = crate::platform::take_hotkey_age_ms();
    let prepared = (|| -> anyhow::Result<_> {
        let kind = match controller.read(cx).state() {
            CaptureState::Selecting(kind) => *kind,
            state => anyhow::bail!("selector opened from invalid state: {state:?}"),
        };
        // Beside the grab rather than before it: `EnumWindows` works from any
        // thread, and the grab takes longer than the listing on its own.
        let listing = std::thread::spawn(|| {
            let started = Instant::now();
            let windows = window_rects::visible_windows();
            (windows, started.elapsed())
        });
        // A selection still open from an earlier hotkey would stay under this one.
        close_region_overlays(cx);
        // The window covers every display, not the one under the pointer: a scrim
        // over one monitor leaves the others bright and live, so a modal selection
        // reads as a half-applied effect and a drag that crosses a seam runs off the
        // edge of the only surface taking mouse events.
        let monitor = virtual_screen();
        // The cursor's display still decides which one GPUI creates the window on,
        // which is what sets its initial DPI - starting on the display the user is
        // looking at beats starting on the primary one and being corrected.
        let (display_id, _) = monitor_under_cursor()?;
        let display = cx
            .find_display(display_id)
            .or_else(|| cx.primary_display())
            .ok_or_else(|| anyhow::anyhow!("no display available"))?;
        Ok((kind, listing, monitor, display))
    })();
    let (kind, listing, monitor, display) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return Task::ready(Err(error)),
    };
    let bounds: Bounds<Pixels> = display.bounds();
    let placement = monitor.clone();
    cx.spawn(async move |cx| {
        let before_freeze = entered.elapsed();
        let frozen = freeze(&monitor);
        let after_freeze = entered.elapsed();
        let (windows, listed) = listing.join().unwrap_or_default();
        tracing::info!(
            count = windows.len(),
            micros = listed.as_micros() as u64,
            waited_micros = (entered.elapsed() - after_freeze).as_micros() as u64,
            "listed windows for the selection overlay"
        );
        // The grab ran outside the update, so a second hotkey, Esc or a
        // cancel may have come in meanwhile: open nothing if the selection
        // is over, and never stack this overlay on one a later hotkey opened.
        let still_selecting = cx.update(|cx| {
            let open = matches!(
                controller.read(cx).state(),
                CaptureState::Selecting(now) if *now == kind
            );
            if open {
                close_region_overlays(cx);
            }
            open
        });
        if !still_selecting {
            return Ok(());
        }
        let handle = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    focus: true,
                    show: true,
                    kind: WindowKind::PopUp,
                    is_movable: false,
                    is_resizable: false,
                    is_minimizable: false,
                    display_id: Some(display.id()),
                    window_background: WindowBackgroundAppearance::Transparent,
                    app_id: Some("com.inspire.rapidcap.selection".into()),
                    ..Default::default()
                },
                |window, cx| {
                    cx.new(|cx| {
                        let mut overlay = RegionOverlay::new(
                            window, cx, controller, kind, monitor, frozen, windows,
                        );
                        overlay.opened = Some(entered);
                        overlay
                    })
                },
            )
        })?;
        let after_open = entered.elapsed();
        // Measured: GPUI treats `window_bounds` as the outer frame, so a window
        // asked to cover a 2560x1440 monitor came out 2576x1448 with its client
        // origin at (0, -4) - the top two pixels of every highlight border were
        // drawn above the screen and clipped. `place_window` strips the frame, which
        // makes client and window rects identical, then positions it in the device
        // pixels the monitor is actually measured in. It is also the only way to
        // reach the virtual screen at all: `window_bounds` is logical and per
        // display, and no logical rectangle describes a desktop whose displays run
        // at different scales.
        if let Some(hwnd) = handle.update(cx, |_view, window, _cx| panel_hwnd(window))? {
            place_window(
                hwnd,
                placement.x,
                placement.y,
                placement.width as i32,
                placement.height as i32,
            );
            // The screenshot is taken 40ms after this window asks to close, which is
            // a bet on how long the compositor takes to stop drawing it. macOS lost
            // that bet: the saved PNG came back with the selection rectangle and the
            // size badge painted into it. Excluding the window settles it instead of
            // lengthening the wait - the overlay is never part of a capture, whether
            // or not it is still on screen when one is taken.
            exclude_from_capture(hwnd);
        }
        tracing::info!(
            since_hotkey_ms,
            before_freeze_ms = before_freeze.as_secs_f64() * 1000.0,
            after_freeze_ms = after_freeze.as_secs_f64() * 1000.0,
            after_open_window_ms = after_open.as_secs_f64() * 1000.0,
            after_place_window_ms = entered.elapsed().as_secs_f64() * 1000.0,
            "overlay open stages"
        );
        Ok(())
    })
}

pub struct RecordingHud {
    controller: Entity<AppController>,
    countdown_since: std::time::Instant,
    /// Last time the pointer was over the bar. Drives the idle fade.
    pointer_seen: std::time::Instant,
    /// Whether the bar has ever dimmed. Until it has there is nothing to fade
    /// back from, and a 240ms ramp up to full on the very first frame would be
    /// 240ms of a dimmed bar over something the user is recording right now.
    has_faded: bool,
    /// The button waiting for its confirming click, and when it was armed.
    armed: Option<(HudAction, std::time::Instant)>,
    /// The label of the button under the pointer, shown in the status well:
    /// a GPUI tooltip would be clipped by the HUD's small window.
    hovered: Option<&'static str>,
    focus: FocusHandle,
    focused: bool,
    _subscription: Subscription,
}

impl RecordingHud {
    fn new(cx: &mut Context<Self>, controller: Entity<AppController>) -> Self {
        let subscription = cx.observe(&controller, |_this, _, cx| cx.notify());
        let opened = std::time::Instant::now();
        cx.spawn(async move |this, cx| {
            // One repaint per second, landing *on* the second boundary instead of
            // five per second hoping to catch it. Everything this drives - the
            // elapsed clock, the countdown, the idle fade - is read with
            // `as_secs()`, so the other four repaints were pure CPU wakeups for
            // a bar whose pixels had not changed.
            loop {
                let elapsed = opened.elapsed();
                let until_next_second =
                    std::time::Duration::from_secs(elapsed.as_secs() + 1) - elapsed;
                cx.background_executor().timer(until_next_second).await;
                if this.update(cx, |_this, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            controller,
            countdown_since: opened,
            pointer_seen: opened,
            has_faded: false,
            armed: None,
            hovered: None,
            focus: cx.focus_handle(),
            focused: false,
            _subscription: subscription,
        }
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        let _ = self.controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::TogglePause, cx)
        });
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        // The controller resolves Stop to the running kind, or Cancel for a
        // delayed still.
        let command = CaptureCommand::Stop;
        let _ = self
            .controller
            .update(cx, |controller, cx| controller.dispatch(command, cx));
    }

    /// First click arms `action`, a second within two seconds runs it.
    fn confirm(&mut self, action: HudAction, cx: &mut Context<Self>) {
        if self.armed_action() == Some(action) {
            self.armed = None;
            let _ = self.controller.update(cx, |controller, cx| {
                controller.dispatch(action.command(), cx)
            });
            return;
        }
        self.armed = Some((action, std::time::Instant::now()));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HUD_CONFIRM_WINDOW).await;
            let _ = this.update(cx, |_this, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    fn armed_action(&self) -> Option<HudAction> {
        self.armed
            .filter(|(_, since)| since.elapsed() < HUD_CONFIRM_WINDOW)
            .map(|(action, _)| action)
    }

    fn hover(&mut self, label: &'static str, hovered: bool, cx: &mut Context<Self>) {
        if hovered {
            self.hovered = Some(label);
        } else if self.hovered == Some(label) {
            self.hovered = None;
        }
        cx.notify();
    }
}

impl Render for RecordingHud {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Focused once, so Esc reaches the bar during the countdown.
        if !self.focused {
            self.focused = true;
            self.focus.focus(window, cx);
        }
        let state = self.controller.read(cx).state().clone();
        let HudFace {
            status,
            clock,
            pause_label,
            pause_icon,
            can_pause,
            dot,
        } = hud_face(
            &state,
            self.countdown_since.elapsed().as_secs() as u8,
            self.controller.read(cx).recording_elapsed().as_secs(),
        );
        // Restart and Delete only mean something once a take exists.
        let armed = self.armed_action().filter(|_| can_pause);
        // An armed button's question, else the hovered button's name, wins
        // the well; the clock is one glance at the pill away either way.
        let (status, clock) = match (armed, self.hovered) {
            (Some(action), _) => (action.question().to_string(), false),
            (None, Some(label)) => (label.to_string(), false),
            (None, None) => (status, clock),
        };
        // Long recordings stop feeling watched: after three quiet seconds the
        // contents drop to 55% and come back on hover. Only while something is
        // running - a countdown is asking a question and has to stay legible.
        // The fill and the border are deliberately not part of it: dimming the
        // whole pill took the background with it, and what was left over a
        // bright desktop was three outlines floating on nothing.
        let faded = matches!(state, CaptureState::Recording(_) | CaptureState::Paused(_))
            && self.pointer_seen.elapsed() >= HUD_FADE_AFTER;
        self.has_faded |= faded;
        let (fade_from, fade_to) = if faded {
            (1.0, theme::HUD_IDLE_OPACITY)
        } else if self.has_faded {
            (theme::HUD_IDLE_OPACITY, 1.0)
        } else {
            (1.0, 1.0)
        };
        let pulsing = matches!(state, CaptureState::Recording(_));
        // The window is a transparent letterbox; the pill inside it is what the
        // user sees, so it can size to its content the way the spec asks.
        theme::ui_text(div())
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_move(cx.listener(|this, _, _, cx| {
                this.pointer_seen = std::time::Instant::now();
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                let counting = matches!(
                    this.controller.read(cx).state(),
                    CaptureState::Countdown(..)
                );
                if event.keystroke.key == "enter" && counting {
                    let _ = this.controller.update(cx, |controller, cx| {
                        controller.dispatch(CaptureCommand::SkipCountdown, cx)
                    });
                } else if event.keystroke.key == "escape" {
                    if matches!(
                        this.controller.read(cx).state(),
                        CaptureState::Countdown(..)
                    ) {
                        this.stop(cx);
                    } else if this.armed.take().is_some() {
                        cx.notify();
                    }
                }
            }))
            .child(
                div()
                    .id("recording-hud")
                    .accessibility_id("rapidcap.hud")
                    .role(Role::Application)
                    .aria_label(t("RapidCap recording controls"))
                    .h(theme::u(theme::HUD_H))
                    .w(theme::u(HUD_PILL_W))
                    .flex()
                    .items_center()
                    .rounded(theme::u(theme::RADIUS_PILL))
                    .border_1()
                    .border_color(theme::glass_edge())
                    .bg(theme::hud_glass())
                    .shadow(vec![gpui::BoxShadow {
                        color: gpui::rgba(0x0000004d).into(),
                        offset: point(theme::u(0.0), theme::u(4.0)),
                        blur_radius: theme::u(12.0),
                        spread_radius: theme::u(0.0),
                        inset: false,
                    }])
                    .text_color(theme::text_primary())
                    .child(
                        // Everything the idle fade applies to, in one element.
                        // The padding and the gap live here rather than on the
                        // pill so the row still measures the same.
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .gap(theme::u(4.0))
                            .pl(theme::u(10.0))
                            .pr(theme::u(5.0))
                            .child(
                                div()
                                    .id("recording-hud-status")
                                    .accessibility_id("rapidcap.hud-status")
                                    .role(Role::Status)
                                    .aria_label(status.clone())
                                    // Takes whatever the fixed-width pill has left over,
                                    // and clips rather than pushes: a long status must
                                    // not be able to move the buttons.
                                    .flex_1()
                                    .min_w(theme::u(0.0))
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    // Centred inside that leftover space, so a short
                                    // running clock is not stranded on the left edge.
                                    .justify_center()
                                    .gap(theme::u(6.0))
                                    .text_ellipsis()
                                    .map(|row| {
                                        if clock {
                                            row.text_size(theme::u(theme::TEXT_SECONDARY))
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .font_features(theme::tabular())
                                        } else {
                                            row.text_size(theme::u(theme::TEXT_CAPTION))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(theme::text_secondary())
                                        }
                                    })
                                    // The dot keeps its size; the text gives way
                                    // and ends in an ellipsis.
                                    .child(div().flex_none().child(motion::status_dot(
                                        "hud-pulse",
                                        theme::STATUS_DOT,
                                        dot,
                                        pulsing,
                                    )))
                                    .child(div().min_w(theme::u(0.0)).truncate().child(status)),
                            )
                            // Every button exists in every state. Dropping one
                            // during the countdown used to slide the stop button
                            // sideways at the exact moment the pointer was heading
                            // for it; they grey out instead.
                            .child(
                                hud_button(
                                    "rapidcap.hud-pause",
                                    pause_label,
                                    pause_icon,
                                    false,
                                    can_pause,
                                )
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    this.hover(pause_label, *hovered, cx)
                                }))
                                .when(can_pause, |button| {
                                    button.on_click(
                                        cx.listener(|this, _, _, cx| this.toggle_pause(cx)),
                                    )
                                }),
                            )
                            .children(
                                [
                                    (
                                        HudAction::Restart,
                                        "rapidcap.hud-restart",
                                        t("Restart recording"),
                                        Icon::Restart,
                                    ),
                                    (
                                        HudAction::Delete,
                                        "rapidcap.hud-delete",
                                        t("Delete recording"),
                                        Icon::Delete,
                                    ),
                                ]
                                .map(
                                    |(action, id, label, icon)| {
                                        hud_button(id, label, icon, false, can_pause)
                                            .when(armed == Some(action), |button| {
                                                button.bg(theme::rec()).text_color(gpui::white())
                                            })
                                            .on_hover(cx.listener(
                                                move |this, hovered: &bool, _, cx| {
                                                    this.hover(label, *hovered, cx)
                                                },
                                            ))
                                            .when(can_pause, |button| {
                                                button.on_click(cx.listener(
                                                    move |this, _, _, cx| this.confirm(action, cx),
                                                ))
                                            })
                                    },
                                ),
                            )
                            .child({
                                let label = if can_pause { t("Stop") } else { t("Cancel") };
                                hud_button("rapidcap.hud-stop", label, Icon::Stop, true, true)
                                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                        this.hover(label, *hovered, cx)
                                    }))
                                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                            })
                            // Linear, because eased opacity reads as a flicker. The id
                            // carries `faded`: `with_animation` restarts when its id
                            // changes, and that restart is the only thing that runs the
                            // fade back up when the pointer returns.
                            .with_animation(
                                ("hud-fade", faded as usize),
                                Animation::new(motion::HUD_FADE),
                                move |row, delta| {
                                    row.opacity(fade_from + (fade_to - fade_from) * delta)
                                },
                            ),
                    ),
            )
    }
}

/// `MM:SS`, zero-padded so the pill does not resize as the timer rolls over.
fn clock(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// The capture kind inside a sentence: "Saving video…".
fn kind_noun(kind: CaptureKind) -> &'static str {
    match kind {
        CaptureKind::Video => t("video"),
        CaptureKind::Gif => "GIF",
        CaptureKind::RegionScreenshot => t("region"),
        CaptureKind::ActiveWindowScreenshot => t("window"),
        CaptureKind::Text => t("text"),
        CaptureKind::Pin => t("pin"),
        CaptureKind::Measure => t("measure"),
    }
}

/// The kind at the start of a sentence: "Video in 3".
fn kind_title(kind: CaptureKind) -> &'static str {
    match kind {
        CaptureKind::Video => t("Video"),
        CaptureKind::Gif => "GIF",
        CaptureKind::RegionScreenshot => t("Region"),
        CaptureKind::ActiveWindowScreenshot => t("Window"),
        CaptureKind::Text => t("Text"),
        CaptureKind::Pin => t("Pin"),
        CaptureKind::Measure => t("Measure"),
    }
}

/// What the pill says and shows, for one capture state.
///
/// Pulled out of `render` so it can be asserted on. The bar is excluded from
/// screen capture - it has to be, or it lands in the recording - which also
/// hides it from the screenshots the interaction suite takes, so its colours
/// cannot be checked from outside the process. This is where that check lives
/// instead.
struct HudFace {
    status: String,
    /// The status is the running clock: 12 semibold tabular, not 11 medium.
    clock: bool,
    pause_label: &'static str,
    pause_icon: Icon,
    can_pause: bool,
    dot: gpui::Hsla,
}

/// The Mac's strings: "Video in 3" during the countdown, the clock while it
/// runs, "Saving video…" at the end.
fn hud_face(state: &CaptureState, countdown_elapsed: u8, recorded: u64) -> HudFace {
    let (status, clock_face, pause_label, pause_icon, can_pause, dot) = match state {
        CaptureState::Countdown(kind, seconds) => (
            t("{kind} in {n}")
                .replace("{kind}", kind_title(*kind))
                .replace(
                    "{n}",
                    &seconds.saturating_sub(countdown_elapsed).to_string(),
                ),
            false,
            t("Pause"),
            Icon::Pause,
            false,
            theme::text_muted(),
        ),
        CaptureState::Recording(_) => (
            clock(recorded),
            true,
            t("Pause"),
            Icon::Pause,
            true,
            theme::accent(),
        ),
        CaptureState::Paused(_) => (
            clock(recorded),
            true,
            t("Resume"),
            Icon::Play,
            true,
            theme::text_pill(),
        ),
        CaptureState::Finalizing(kind) => (
            t("Saving {kind}…").replace("{kind}", kind_noun(*kind)),
            false,
            t("Pause"),
            Icon::Pause,
            false,
            theme::text_muted(),
        ),
        _ => (
            t("Closing…").into(),
            false,
            t("Pause"),
            Icon::Pause,
            false,
            theme::text_muted(),
        ),
    };
    HudFace {
        status,
        clock: clock_face,
        pause_label,
        pause_icon,
        can_pause,
        dot,
    }
}

/// Circular icon button, 24px inside a 34px pill. Text labels cost width the
/// HUD does not have — `aria_label` carries the name.
fn hud_button(
    id: &'static str,
    label: &'static str,
    icon: Icon,
    primary: bool,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let (rest_bg, hover_bg, active_bg, colour) = if primary {
        (
            theme::accent(),
            theme::accent().opacity(0.85),
            theme::accent().opacity(0.7),
            gpui::white(),
        )
    } else {
        (
            gpui::transparent_black(),
            theme::glass_hover(),
            theme::glass_pressed(),
            theme::text_pill(),
        )
    };
    div()
        .id(id)
        .accessibility_id(id)
        .role(Role::Button)
        .aria_label(label)
        .size(theme::u(HUD_BUTTON))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(theme::u(theme::RADIUS_PILL))
        // No border. Two outlined circles inside an outlined 36px pill read as
        // three stacked rings rather than as buttons; the stop button carries
        // its fill and the pause button its hover fill, which is enough.
        .bg(rest_bg)
        .text_color(colour)
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(move |style| style.bg(hover_bg))
                .active(move |style| style.bg(active_bg))
        })
        .when(!enabled, |button| button.opacity(HUD_DISABLED_OPACITY))
        // One size for every HUD button. The stop icon used to render two pixels
        // smaller than the pause icon, which read as the row resizing whenever
        // the state changed.
        .child(icon.element(theme::u(HUD_ICON), colour))
}

pub fn open_recording_hud(
    cx: &mut App,
    controller: Entity<AppController>,
    target: CaptureTarget,
) -> anyhow::Result<WindowHandle<RecordingHud>> {
    let region = match &target {
        CaptureTarget::Region(region) | CaptureTarget::Window { region, .. } => region.clone(),
    };
    let badge_controller = controller.clone();
    // Every number below is a device pixel, because the region is. GPUI's
    // display bounds are logical, and mixing the two put the bar above a region
    // that had room under it and left it off centre by half the difference
    // between the pill's logical and physical width.
    // The region's display, not the cursor's. Once a selection can be dragged
    // across a seam the two are different displays, and the bar has to be
    // measured and clamped against the one it is going to sit on.
    let (display_id, monitor) = monitor_containing(&region)?;
    let scale = cx
        .find_display(display_id)
        .or_else(|| cx.primary_display())
        .map_or(1.0, |display| {
            monitor.width as f32 / f32::from(display.bounds().size.width)
        });
    let width = theme::scaled(HUD_WINDOW_W) * scale;
    let height = theme::scaled(HUD_WINDOW_H) * scale;
    // The Mac's 10 between region and pill, less the letterbox margin the
    // pill already sits inside.
    let gap = theme::scaled(HUD_GAP - HUD_WINDOW_PAD) * scale;
    let (x, y) = hud_origin(&region, &monitor, width, height, gap);
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                // Logical, which is the only unit GPUI accepts here. The
                // device-pixel placement below is what actually lands.
                origin: point(px(x / scale), px(y / scale)),
                size: size(theme::u(HUD_WINDOW_W), theme::u(HUD_WINDOW_H)),
            })),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            // Transparent so the pill inside can be content-sized: an opaque
            // window would paint its own rectangle around it.
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("com.inspire.rapidcap.recording-hud".into()),
            ..Default::default()
        },
        |_window, cx| cx.new(|cx| RecordingHud::new(cx, controller)),
    )?;
    // `hud_origin` works in device pixels because the region does; GPUI's
    // window bounds are logical, so on a scaled display the bar landed short of
    // where it was aimed. Moving the HWND afterwards skips the conversion, and
    // strips the Windows 11 border DWM draws around a transparent popup.
    if let Some(hwnd) = handle.update(cx, |_view, window, _cx| panel_hwnd(window))? {
        // Rounded, not truncated. A pill centred at 707.5 truncates to 707 and
        // sits a pixel left of the region it belongs to, which is visible next
        // to a selection rectangle drawn on the exact boundary.
        let (x, y) = (x.round() as i32, y.round() as i32);
        let (width, height) = (width.round() as i32, height.round() as i32);
        outside_update(cx, move || place_window(hwnd, x, y, width, height));
        // The bar is up for the whole take, over the region being recorded, so
        // without this it is in the file.
        exclude_from_capture(hwnd);
        // Windows has no equivalent for one rectangle inside a window - the
        // DWM backdrops apply to a whole window - so the pill stays opaque
        // there and this is macOS only.
        #[cfg(target_os = "macos")]
        crate::platform::blur_behind(
            hwnd,
            theme::scaled(HUD_PILL_W),
            theme::scaled(theme::HUD_H),
            theme::scaled(theme::pill_radius(theme::HUD_H)),
        );
    }
    if matches!(
        badge_controller.read(cx).state(),
        CaptureState::Countdown(..)
    ) {
        // Not fatal: the HUD still counts down in words without it.
        let _ = open_countdown_badge(cx, badge_controller, &region, scale);
    }
    Ok(handle)
}

/// The Mac's countdown badge: a 92 glass circle centred in the region, the
/// number inside it, an accent ring pulsing out from 1 to 1.25.
pub struct CountdownBadge {
    controller: Entity<AppController>,
    since: std::time::Instant,
    _subscription: Subscription,
}

const BADGE: f32 = 92.0;
/// Room for the ring at its widest, 1.25 × the badge.
const BADGE_WINDOW: f32 = 116.0;

impl Render for CountdownBadge {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let CaptureState::Countdown(_, seconds) = *self.controller.read(cx).state() else {
            // The countdown is over or cancelled: nothing left to show.
            window.remove_window();
            return div().into_any_element();
        };
        let left = seconds.saturating_sub(self.since.elapsed().as_secs() as u8);
        theme::ui_text(div())
            .size_full()
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .absolute()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .rounded(theme::u(theme::RADIUS_PILL))
                            .border_2()
                            .border_color(theme::accent().opacity(0.6))
                            .with_animation(
                                "countdown-ring",
                                Animation::new(std::time::Duration::from_secs(1)).repeat(),
                                |ring, delta| {
                                    ring.size(theme::u(BADGE * (1.0 + 0.25 * delta)))
                                        .opacity(1.0 - delta)
                                },
                            ),
                    ),
            )
            .child(
                div()
                    .id("countdown-badge")
                    .accessibility_id("rapidcap.countdown-badge")
                    .role(Role::Button)
                    .aria_label(t("Start now"))
                    .cursor_pointer()
                    // A click on the number skips the wait; Esc and the HUD's
                    // stop button are the ways out.
                    .on_click(cx.listener(|this, _, _, cx| {
                        let _ = this.controller.update(cx, |controller, cx| {
                            controller.dispatch(CaptureCommand::SkipCountdown, cx)
                        });
                    }))
                    .size(theme::u(BADGE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::u(theme::RADIUS_PILL))
                    .border_1()
                    .border_color(theme::glass_edge())
                    .bg(theme::hud_glass())
                    .text_color(theme::text_primary())
                    .text_size(theme::u(44.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .font_features(theme::tabular())
                    .child(left.to_string()),
            )
            .into_any_element()
    }
}

fn open_countdown_badge(
    cx: &mut App,
    controller: Entity<AppController>,
    region: &PhysicalRegion,
    scale: f32,
) -> anyhow::Result<()> {
    let side = theme::scaled(BADGE_WINDOW) * scale;
    let x = region.x as f32 + (region.width as f32 - side) / 2.0;
    let y = region.y as f32 + (region.height as f32 - side) / 2.0;
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(x / scale), px(y / scale)),
                size: size(theme::u(BADGE_WINDOW), theme::u(BADGE_WINDOW)),
            })),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("com.inspire.rapidcap.countdown".into()),
            ..Default::default()
        },
        |_window, cx| {
            cx.new(|cx| {
                let subscription = cx.observe(&controller, |_, _, cx| cx.notify());
                // One repaint per second for the number; the ring animates itself.
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(250))
                            .await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                })
                .detach();
                CountdownBadge {
                    controller,
                    since: std::time::Instant::now(),
                    _subscription: subscription,
                }
            })
        },
    )?;
    if let Some(hwnd) = handle.update(cx, |_view, window, _cx| panel_hwnd(window))? {
        let (x, y, side) = (x.round() as i32, y.round() as i32, side.round() as i32);
        outside_update(cx, move || place_window(hwnd, x, y, side, side));
        // Over the region being recorded, so it must stay out of the file.
        exclude_from_capture(hwnd);
    }
    Ok(())
}

/// A GPUI window's real `HWND`.
fn panel_hwnd(window: &Window) -> Option<isize> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(isize::from(handle.hwnd)),
        RawWindowHandle::AppKit(handle) => Some(handle.ns_view.as_ptr() as isize),
        _ => None,
    }
}

/// The transparent letterbox the HUD pill floats in.
const HUD_WINDOW_PAD: f32 = 8.0;
const HUD_WINDOW_W: f32 = HUD_PILL_W + HUD_WINDOW_PAD * 2.0;
const HUD_WINDOW_H: f32 = theme::HUD_H + HUD_WINDOW_PAD * 2.0;
/// Region bottom to pill top, as on the Mac.
const HUD_GAP: f32 = 10.0;

/// Below the region and centred on it — controls belong under the thing they
/// control. Falls back above when the region is near the screen bottom, and
/// inside it when neither fits.
///
/// Everything here is a device pixel, including `gap`, because the region is.
/// The gap arrives already scaled rather than being read from the theme: a
/// design-pixel constant compared against device coordinates draws the bar
/// closer to the region than the design asks for, by exactly the display and
/// text scale.
fn hud_origin(
    region: &PhysicalRegion,
    monitor: &PhysicalRegion,
    width: f32,
    height: f32,
    gap: f32,
) -> (f32, f32) {
    let region_bottom = (region.y + region.height as i32) as f32;
    let below = region_bottom + gap;
    let above = region.y as f32 - gap - height;

    // A display is not a screen at the origin. One placed left of or above the
    // primary display has negative coordinates, so every clamp below is against
    // its own edges - clamping to zero pushed the bar onto the primary display,
    // which is not the one the region is on.
    let left = monitor.x as f32;
    let top = monitor.y as f32;
    let right = (monitor.x + monitor.width as i32) as f32;
    let bottom = (monitor.y + monitor.height as i32) as f32;

    let y = if below + height <= bottom {
        below
    } else if above >= top {
        above
    } else {
        // Region fills the display: sit inside its bottom edge.
        region_bottom - gap - height
    };
    let x = region.x as f32 + (region.width as f32 - width) / 2.0;
    // `max(left)` on the upper bound because a pill wider than the display has
    // no in-bounds position, and the left edge is the less wrong of the two.
    (x.clamp(left, (right - width).max(left)), y.max(top))
}

pub fn close_recording_hud<C: gpui::AppContext>(
    handle: &mut Option<WindowHandle<RecordingHud>>,
    cx: &mut C,
) {
    if let Some(handle) = handle.take() {
        let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
    }
}

fn selected_target(
    kind: CaptureKind,
    start: (i32, i32),
    end: (i32, i32),
    hovered: Option<&CaptureTarget>,
) -> Option<CaptureTarget> {
    if is_region_drag(kind, start, end) {
        PhysicalRegion::from_drag(start, end).map(CaptureTarget::Region)
    } else {
        hovered.cloned()
    }
}

/// Has the pointer travelled far enough for this press to mean a region?
///
/// Four physical pixels of slack, so the hand shake in a click does not turn a
/// window pick into a one-pixel region. A window screenshot never reads a drag
/// at all - its target is always the window under the pointer.
fn is_region_drag(kind: CaptureKind, start: (i32, i32), end: (i32, i32)) -> bool {
    kind != CaptureKind::ActiveWindowScreenshot
        && (start.0.abs_diff(end.0) >= 4 || start.1.abs_diff(end.1) >= 4)
}

fn physical_point(point: Point<Pixels>, monitor: &PhysicalRegion, scale_factor: f32) -> (i32, i32) {
    (
        monitor.x + (point.x.as_f32() * scale_factor).round() as i32,
        monitor.y + (point.y.as_f32() * scale_factor).round() as i32,
    )
}

#[cfg(test)]
mod tests {
    use gpui::{point, px};
    use rapidcap_capture::CaptureKind;

    use super::*;

    #[test]
    fn ruler_labels_stay_on_the_display() {
        let screen = Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(600.0)));
        let pill = size(px(60.0), px(19.0));
        // Above the top edge and past the right edge: pulled back inside.
        assert_eq!(
            clamp_into(point(px(780.0), px(-10.0)), pill, screen),
            point(px(740.0), px(0.0))
        );
        assert_eq!(
            clamp_into(point(px(10.0), px(590.0)), pill, screen),
            point(px(10.0), px(581.0))
        );
        let inside = point(px(100.0), px(100.0));
        assert_eq!(clamp_into(inside, pill, screen), inside);
    }

    #[test]
    fn local_logical_point_converts_to_monitor_physical_point() {
        let monitor = PhysicalRegion {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(
            physical_point(point(px(100.0), px(80.0)), &monitor, 1.5),
            (-1770, 120)
        );
    }

    #[test]
    fn click_selects_hovered_window_for_window_capture() {
        let hovered = CaptureTarget::Window {
            hwnd: 7,
            region: PhysicalRegion {
                x: 10,
                y: 20,
                width: 300,
                height: 200,
            },
            process_name: "Code".into(),
        };
        assert_eq!(
            selected_target(
                CaptureKind::ActiveWindowScreenshot,
                (50, 50),
                (50, 50),
                Some(&hovered)
            ),
            Some(hovered)
        );
    }

    #[test]
    fn recording_drag_selects_region_instead_of_hovered_window() {
        let hovered = CaptureTarget::Window {
            hwnd: 7,
            region: PhysicalRegion {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            process_name: "Code".into(),
        };
        assert_eq!(
            selected_target(CaptureKind::Video, (20, 30), (220, 130), Some(&hovered)),
            Some(CaptureTarget::Region(PhysicalRegion {
                x: 20,
                y: 30,
                width: 200,
                height: 100
            }))
        );
    }

    #[test]
    fn a_press_with_no_travel_is_not_a_region_drag() {
        // The bug this guards: mouse-down set start and current to the same
        // point, the render read that as a drag, and the window outline the
        // user was aiming at became a 0 x 0 rect. Mouse-up then picked the
        // window anyway, so the overlay showed one thing and did another.
        assert!(!is_region_drag(CaptureKind::Video, (400, 300), (400, 300)));
        assert!(!is_region_drag(CaptureKind::Video, (400, 300), (403, 303)));
        assert!(is_region_drag(CaptureKind::Video, (400, 300), (404, 300)));
        assert!(!is_region_drag(
            CaptureKind::ActiveWindowScreenshot,
            (400, 300),
            (900, 800)
        ));
    }

    #[test]
    fn hud_sits_below_the_region_unless_there_is_no_room() {
        let screen = PhysicalRegion {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        // Device pixels, the unit the caller works in. Held apart from
        // `theme::GAP` so the assertions read against a number rather than
        // against the same expression the function evaluates.
        let gap = 12.0;
        let region = PhysicalRegion {
            x: 400,
            y: 200,
            width: 800,
            height: 400,
        };

        // Normal: one gap under the bottom edge, centred on the region.
        let (x, y) = hud_origin(&region, &screen, HUD_WINDOW_W, HUD_WINDOW_H, gap);
        assert_eq!(y, 600.0 + gap);
        assert_eq!(x, 400.0 + (800.0 - HUD_WINDOW_W) / 2.0);

        // No room below: flip above the top edge.
        let low = PhysicalRegion {
            x: 400,
            y: 600,
            width: 800,
            height: 460,
        };
        let (_, y) = hud_origin(&low, &screen, HUD_WINDOW_W, HUD_WINDOW_H, gap);
        assert_eq!(y, 600.0 - gap - HUD_WINDOW_H);

        // Region fills the display: sit inside its bottom edge.
        let full = PhysicalRegion {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let (x, y) = hud_origin(&full, &screen, HUD_WINDOW_W, HUD_WINDOW_H, gap);
        assert_eq!(y, 1080.0 - gap - HUD_WINDOW_H);
        assert!(x >= 0.0, "the HUD never starts off the left edge");

        // A region narrower than the pill still clamps on screen.
        let narrow = PhysicalRegion {
            x: 10,
            y: 100,
            width: 120,
            height: 80,
        };
        let (x, _) = hud_origin(&narrow, &screen, HUD_WINDOW_W, HUD_WINDOW_H, gap);
        assert_eq!(x, 0.0);
    }

    #[test]
    fn hud_clamps_to_the_display_the_region_is_on_not_to_the_origin() {
        // A second display left of the primary one runs from x = -1920 to 0.
        // The old code clamped x and y to zero, which put the bar on the
        // primary display - the one the user was not recording.
        let left_of_primary = PhysicalRegion {
            x: -1920,
            y: -180,
            width: 1920,
            height: 1080,
        };
        let gap = 12.0;
        let narrow = PhysicalRegion {
            x: -1910,
            y: -100,
            width: 120,
            height: 80,
        };
        let (x, y) = hud_origin(&narrow, &left_of_primary, HUD_WINDOW_W, HUD_WINDOW_H, gap);
        assert_eq!(x, -1920.0, "the bar stays on the display it belongs to");
        assert_eq!(y, -20.0 + gap, "a gap under a region whose y is negative");

        // Nothing below and nothing above: the display's own top edge is the
        // floor, not y = 0.
        let full = PhysicalRegion {
            x: -1920,
            y: -180,
            width: 1920,
            height: 1080,
        };
        let (_, y) = hud_origin(&full, &left_of_primary, HUD_WINDOW_W, HUD_WINDOW_H, gap);
        assert_eq!(y, 900.0 - gap - HUD_WINDOW_H);
    }

    #[test]
    fn the_dot_is_accent_only_while_something_is_being_recorded() {
        // The dot is the one thing on the bar that says whether frames are
        // being written, so the states around a recording have to be able to
        // tell themselves apart at a glance.
        let face = |state| hud_face(&state, 0, 27).dot;
        assert_eq!(
            face(CaptureState::Recording(CaptureKind::Video)),
            theme::accent()
        );
        assert_ne!(
            face(CaptureState::Paused(CaptureKind::Video)),
            theme::accent()
        );
        assert_ne!(
            face(CaptureState::Countdown(CaptureKind::Video, 3)),
            theme::accent()
        );
        assert_ne!(
            face(CaptureState::Finalizing(CaptureKind::Video)),
            theme::accent()
        );
    }

    #[test]
    fn the_countdown_names_the_target_and_the_recording_only_keeps_the_clock() {
        // The countdown is the last chance to cancel, so it spells out what is
        // about to be recorded. Once it is running the pill is a fixed width
        // and the clock is the only thing worth that width.
        let counting = hud_face(&CaptureState::Countdown(CaptureKind::Video, 3), 1, 0);
        assert_eq!(counting.status, "Video in 2");
        assert!(!counting.can_pause, "nothing to pause before it starts");

        let running = hud_face(&CaptureState::Recording(CaptureKind::Video), 0, 87);
        assert_eq!(running.status, "01:27");
        assert!(running.can_pause);
    }

    #[test]
    fn the_pause_button_offers_the_action_the_state_is_missing() {
        // Pressing pause has to leave a button that resumes, or a paused
        // recording is a stuck one.
        let running = hud_face(&CaptureState::Recording(CaptureKind::Gif), 0, 0);
        assert_eq!(running.pause_label, "Pause");
        assert_eq!(running.pause_icon, Icon::Pause);

        let paused = hud_face(&CaptureState::Paused(CaptureKind::Gif), 0, 0);
        assert_eq!(paused.pause_label, "Resume");
        assert_eq!(paused.pause_icon, Icon::Play);
        assert!(paused.can_pause, "a paused recording must be resumable");
    }
}
