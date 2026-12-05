//! The screenshot editor: annotate a capture, frame it, copy or save it.
//!
//! Annotations are a vector list in image pixels. Every committed change
//! re-renders the picture through [`rapidcap_capture::render`], the same call
//! Copy and Save export, so the file is what the window showed. The shape
//! being dragged is the only thing drawn by GPUI directly, so a pen stroke
//! does not re-render the whole image per mouse move.
//!
//! One editor window, reused: opening another capture replaces the one shown.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, BorderStyle, Bounds, ClickEvent, Context, Entity, FocusHandle, Global, Hsla, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels,
    Point as GPoint, Render, RenderImage, SharedString, TextRun, Window, WindowBounds,
    WindowHandle, WindowOptions, canvas, div, linear_color_stop, linear_gradient, outline, point,
    prelude::*, px, size,
};
use rapidcap_capture::{
    Annotation, Backdrop, Beautify, CaptureEvent, GRADIENTS, Point, Rendered, SOLID, SavedCapture,
    crop_bounds, edited_path, render, save_rendered, write_clipboard,
};

use crate::controller::AppController;
use crate::controls::{action_button, segment, segmented, toggle, toggle_enabled};
use crate::i18n::t;
use crate::icons::Icon;
use crate::theme;
use crate::window::{custom_titlebar_options, window_titlebar};

/// Text and its measurements. SemiBold reads on busy screenshots.
const FONT: &[u8] = include_bytes!("../assets/fonts/Inter-SemiBold.ttf");

const WIDTH: f32 = 1100.0;
const HEIGHT: f32 = 760.0;
const MIN_WIDTH: f32 = 720.0;
const MIN_HEIGHT: f32 = 480.0;
const SWATCH: f32 = 16.0;
const SLIDER_W: f32 = 96.0;

const COLORS: [[u8; 3]; 6] = [
    [0xef, 0x44, 0x44],
    [0xfa, 0xcc, 0x15],
    [0x22, 0xc5, 0x5e],
    [0x3b, 0x82, 0xf6],
    [0x11, 0x11, 0x11],
    [0xff, 0xff, 0xff],
];
const COLOR_IDS: [&str; 6] = [
    "editor-color-0",
    "editor-color-1",
    "editor-color-2",
    "editor-color-3",
    "editor-color-4",
    "editor-color-5",
];
/// Stroke widths in image pixels, and the text size each one picks.
const STROKES: [f32; 3] = [2.0, 4.0, 8.0];
const TEXT_SIZES: [f32; 3] = [18.0, 28.0, 44.0];
/// Step badge diameters, one per stroke size.
const STEP_SIZES: [f32; 3] = [22.0, 30.0, 42.0];
const STROKE_IDS: [&str; 3] = ["editor-stroke-0", "editor-stroke-1", "editor-stroke-2"];
/// Highlighter width as a multiple of the stroke.
const HIGHLIGHT_K: f32 = 4.0;
const PADDING_MAX: u32 = 128;
const RADIUS_MAX: u32 = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tool {
    Select,
    Pen,
    Arrow,
    Rect,
    Ellipse,
    Text,
    Blur,
    Highlighter,
    Line,
    Step,
    Spotlight,
    Crop,
}

impl Tool {
    const ALL: [Tool; 12] = [
        Tool::Select,
        Tool::Pen,
        Tool::Arrow,
        Tool::Rect,
        Tool::Ellipse,
        Tool::Text,
        Tool::Blur,
        Tool::Highlighter,
        Tool::Line,
        Tool::Step,
        Tool::Spotlight,
        Tool::Crop,
    ];

    fn label(self) -> &'static str {
        match self {
            Tool::Select => t("Select"),
            Tool::Pen => t("Pen"),
            Tool::Arrow => t("Arrow"),
            Tool::Rect => t("Rectangle"),
            Tool::Ellipse => t("Ellipse"),
            Tool::Text => t("Text"),
            Tool::Blur => t("Blur"),
            Tool::Highlighter => t("Highlighter"),
            Tool::Line => t("Line"),
            Tool::Step => t("Step"),
            Tool::Spotlight => t("Spotlight"),
            Tool::Crop => t("Crop"),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Tool::Select => "editor-tool-select",
            Tool::Pen => "editor-tool-pen",
            Tool::Arrow => "editor-tool-arrow",
            Tool::Rect => "editor-tool-rect",
            Tool::Ellipse => "editor-tool-ellipse",
            Tool::Text => "editor-tool-text",
            Tool::Blur => "editor-tool-blur",
            Tool::Highlighter => "editor-tool-highlighter",
            Tool::Line => "editor-tool-line",
            Tool::Step => "editor-tool-step",
            Tool::Spotlight => "editor-tool-spotlight",
            Tool::Crop => "editor-tool-crop",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Tool::Select => Icon::Cursor,
            Tool::Pen => Icon::Pen,
            Tool::Arrow => Icon::Arrow,
            Tool::Rect => Icon::Square,
            Tool::Ellipse => Icon::Circle,
            Tool::Text => Icon::Type,
            Tool::Blur => Icon::Blur,
            Tool::Highlighter => Icon::Highlighter,
            Tool::Line => Icon::Line,
            Tool::Step => Icon::Step,
            Tool::Spotlight => Icon::Spotlight,
            Tool::Crop => Icon::Crop,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Tool::Select => "v",
            Tool::Pen => "p",
            Tool::Arrow => "a",
            Tool::Rect => "r",
            Tool::Ellipse => "e",
            Tool::Text => "t",
            Tool::Blur => "b",
            Tool::Highlighter => "h",
            Tool::Line => "l",
            Tool::Step => "n",
            Tool::Spotlight => "s",
            Tool::Crop => "c",
        }
    }

    fn from_key(key: &str) -> Option<Tool> {
        Tool::ALL.into_iter().find(|tool| tool.key() == key)
    }
}

/// The slider being dragged, if any.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Slider {
    Padding,
    Radius,
}

/// A pointer gesture in progress, in image pixels.
#[derive(Clone, Debug)]
enum Drag {
    Draw {
        points: Vec<Point>,
    },
    Move {
        index: usize,
        from: Point,
        to: Point,
    },
}

/// Open screenshots in the editor when the setting asks for it.
pub fn install(cx: &mut App, controller: &Entity<AppController>) {
    cx.subscribe(controller, |controller, event: &CaptureEvent, cx| {
        let CaptureEvent::OutputSaved(output) = event else {
            return;
        };
        if output.recorded.is_some()
            || !controller.read(cx).settings().screenshot.opens_editor()
            || !is_image(&output.path)
        {
            return;
        }
        if let Err(error) = open_editor(&output.path, cx) {
            tracing::error!(%error, path = %output.path.display(), "open screenshot editor");
        }
    })
    .detach();
}

fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg"))
}

#[derive(Default)]
struct Slot(Option<WindowHandle<EditorView>>);

impl Global for Slot {}

/// Show `path` in the editor window, opening it if none is up. A window
/// with edits keeps them: the new image gets its own window instead.
pub fn open_editor(path: &Path, cx: &mut App) -> anyhow::Result<()> {
    let source = image::open(path)?.to_rgba8();
    if let Some(handle) = cx.try_global::<Slot>().and_then(|slot| slot.0)
        && handle
            .update(cx, |view, window, cx| {
                if view.dirty() {
                    return false;
                }
                view.load(path, source.clone(), window, cx);
                window.activate_window();
                true
            })
            .unwrap_or(false)
    {
        return Ok(());
    }
    let bounds = Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx);
    let path = path.to_path_buf();
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
            focus: true,
            show: true,
            app_id: Some("com.inspire.rapidcap.editor".into()),
            titlebar: Some(custom_titlebar_options("RapidCap")),
            ..Default::default()
        },
        |window, cx| {
            cx.new(|cx| {
                let mut view = EditorView::new(cx.focus_handle());
                view.load(&path, source, window, cx);
                view
            })
        },
    )?;
    cx.set_global(Slot(Some(handle)));
    // The screenshot flow raises the panel right after it reports the save,
    // which would bury a window opened from that report. Come back on top.
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(200))
            .await;
        let _ = handle.update(cx, |_, window, _| window.activate_window());
    })
    .detach();
    Ok(())
}

pub struct EditorView {
    path: PathBuf,
    source: Arc<image::RgbaImage>,
    shapes: Vec<Annotation>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// A crop rect drawn but not applied yet: Enter applies, Esc drops it.
    crop_draft: Option<[Point; 2]>,
    tool: Tool,
    color: usize,
    stroke: usize,
    beautify: Beautify,
    /// The look at load time; a different one is an unsaved edit.
    loaded_beautify: Beautify,
    /// Bumped on every load so a late Save/Copy result can tell it is stale.
    generation: u64,
    overwrite: bool,
    selected: Option<usize>,
    editing: Option<usize>,
    drag: Option<Drag>,
    sliding: Option<Slider>,
    rendered: Option<Rendered>,
    shown: Option<Arc<RenderImage>>,
    status: Option<SharedString>,
    area: Rc<Cell<Bounds<Pixels>>>,
    padding_track: Rc<Cell<Bounds<Pixels>>>,
    radius_track: Rc<Cell<Bounds<Pixels>>>,
    focus_handle: FocusHandle,
}

impl EditorView {
    fn new(focus_handle: FocusHandle) -> Self {
        Self {
            path: PathBuf::new(),
            source: Arc::new(image::RgbaImage::new(1, 1)),
            shapes: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            crop_draft: None,
            tool: Tool::Arrow,
            color: 0,
            stroke: 1,
            beautify: Beautify::default(),
            loaded_beautify: Beautify::default(),
            generation: 0,
            overwrite: false,
            selected: None,
            editing: None,
            drag: None,
            sliding: None,
            rendered: None,
            shown: None,
            status: None,
            area: Rc::default(),
            padding_track: Rc::default(),
            radius_track: Rc::default(),
            focus_handle,
        }
    }

    /// Annotations or beautify changed since load: replacing would lose them.
    fn dirty(&self) -> bool {
        !self.undo.is_empty() || !self.redo.is_empty() || self.beautify != self.loaded_beautify
    }

    fn load(
        &mut self,
        path: &Path,
        source: image::RgbaImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path = path.to_path_buf();
        self.source = Arc::new(source);
        self.shapes.clear();
        self.undo.clear();
        self.redo.clear();
        self.selected = None;
        self.editing = None;
        self.drag = None;
        self.status = None;
        self.crop_draft = None;
        // Crop belongs to one capture; the frame style carries over.
        self.beautify.crop = None;
        self.loaded_beautify = self.beautify;
        self.generation = self.generation.wrapping_add(1);
        window.set_window_title(&format!("{} - {}", file_name(path), t("Editor")));
        self.focus_handle.focus(window, cx);
        self.refresh(window, cx);
    }

    /// Re-render the picture after a committed change.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (w, h) = self.source.dimensions();
        match render(
            self.source.as_raw(),
            w,
            h,
            &self.shapes,
            &self.beautify,
            FONT,
        ) {
            Ok(rendered) => {
                let mut bgra = rendered.rgba.clone();
                for px in bgra.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
                if let Some(frame) =
                    image::RgbaImage::from_raw(rendered.width, rendered.height, bgra)
                {
                    let next = Arc::new(RenderImage::new(vec![image::Frame::new(frame)]));
                    if let Some(old) = self.shown.replace(next) {
                        let _ = window.drop_image(old);
                    }
                }
                self.rendered = Some(rendered);
            }
            Err(error) => tracing::error!(%error, "render screenshot annotations"),
        }
        cx.notify();
    }

    fn color(&self) -> [u8; 3] {
        COLORS[self.color]
    }

    fn snapshot(&self) -> Snapshot {
        (self.shapes.clone(), self.beautify.crop)
    }

    fn restore(&mut self, (shapes, crop): Snapshot) -> Snapshot {
        let current = (
            std::mem::replace(&mut self.shapes, shapes),
            self.beautify.crop,
        );
        self.beautify.crop = crop;
        current
    }

    fn checkpoint(&mut self) {
        self.undo.push(self.snapshot());
        self.redo.clear();
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_text(window, cx);
        if let Some(previous) = self.undo.pop() {
            let current = self.restore(previous);
            self.redo.push(current);
            self.selected = None;
            self.crop_draft = None;
            self.refresh(window, cx);
        }
    }

    fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_text(window, cx);
        if let Some(next) = self.redo.pop() {
            let current = self.restore(next);
            self.undo.push(current);
            self.selected = None;
            self.crop_draft = None;
            self.refresh(window, cx);
        }
    }

    /// Crop to the drawn rect, as one undoable step.
    fn apply_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.crop_draft.take() {
            self.checkpoint();
            self.beautify.crop = Some(draft);
            self.refresh(window, cx);
        }
    }

    /// Source-pixel position of the shown picture's top-left (non-zero
    /// after a crop).
    fn crop_offset(&self) -> Point {
        self.visible()[0]
    }

    /// The source-pixel rect the picture shows: the whole image, or the crop.
    fn visible(&self) -> [Point; 2] {
        let (w, h) = (self.source.width(), self.source.height());
        let [x0, y0, x1, y1] = self
            .beautify
            .crop
            .and_then(|crop| crop_bounds(crop, w, h))
            .unwrap_or([0, 0, w, h]);
        [
            Point::new(x0 as f32, y0 as f32),
            Point::new(x1 as f32, y1 as f32),
        ]
    }

    /// `[a, b]` as min/max corners clipped to the visible picture; `None`
    /// when nothing of it is visible.
    fn clip_to_visible(&self, [a, b]: [Point; 2]) -> Option<[Point; 2]> {
        let [lo, hi] = self.visible();
        let min = Point::new(a.x.min(b.x).max(lo.x), a.y.min(b.y).max(lo.y));
        let max = Point::new(a.x.max(b.x).min(hi.x), a.y.max(b.y).min(hi.y));
        (max.x - min.x >= 1.0 && max.y - min.y >= 1.0).then_some([min, max])
    }

    fn is_visible(&self, at: Point) -> bool {
        let [lo, hi] = self.visible();
        at.x >= lo.x && at.x <= hi.x && at.y >= lo.y && at.y <= hi.y
    }

    fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected.take()
            && index < self.shapes.len()
        {
            self.checkpoint();
            self.shapes.remove(index);
            self.editing = None;
            self.refresh(window, cx);
        }
    }

    fn set_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_text(window, cx);
        self.tool = tool;
        if tool != Tool::Crop {
            self.crop_draft = None;
            self.status = None;
        } else {
            self.status = Some(t("Enter crops, Esc cancels").into());
        }
        if tool != Tool::Select {
            self.selected = None;
        }
        cx.notify();
    }

    /// End text entry; an empty text box is dropped, not kept invisible.
    fn finish_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.editing.take() else {
            return;
        };
        if matches!(self.shapes.get(index), Some(Annotation::Text { text, .. }) if text.is_empty())
        {
            self.shapes.remove(index);
            self.selected = None;
            self.refresh(window, cx);
        }
        cx.notify();
    }

    /// Image-pixel position of a window position, given the area bounds.
    fn to_image(&self, position: GPoint<Pixels>) -> Option<Point> {
        let rendered = self.rendered.as_ref()?;
        let (origin, scale) = fit(self.area.get(), rendered.width, rendered.height);
        let pad = self.beautify.effective_padding() as f32;
        let offset = self.crop_offset();
        Some(Point::new(
            f32::from(position.x - origin.x) / scale - pad + offset.x,
            f32::from(position.y - origin.y) / scale - pad + offset.y,
        ))
    }

    fn hit(&self, at: Point) -> Option<usize> {
        const SLOP: f32 = 4.0;
        // Padding over cropped-away pixels must not pick hidden shapes.
        if !self.is_visible(at) {
            return None;
        }
        self.shapes.iter().rposition(|shape| {
            let (min, max) = shape.bounds(FONT);
            at.x >= min.x - SLOP
                && at.x <= max.x + SLOP
                && at.y >= min.y - SLOP
                && at.y <= max.y + SLOP
        })
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        let Some(at) = self.to_image(event.position) else {
            return;
        };
        self.status = None;
        match self.tool {
            Tool::Select => {
                self.finish_text(window, cx);
                self.selected = self.hit(at);
                if let Some(index) = self.selected {
                    self.drag = Some(Drag::Move {
                        index,
                        from: at,
                        to: at,
                    });
                }
            }
            Tool::Text => {
                self.finish_text(window, cx);
                let existing = self
                    .hit(at)
                    .filter(|&i| matches!(self.shapes[i], Annotation::Text { .. }));
                self.checkpoint();
                let index = existing.unwrap_or_else(|| {
                    let size = TEXT_SIZES[self.stroke];
                    self.shapes.push(Annotation::Text {
                        at: Point::new(at.x, at.y - size * 0.6),
                        text: String::new(),
                        color: self.color(),
                        size,
                    });
                    self.shapes.len() - 1
                });
                self.editing = Some(index);
                self.selected = Some(index);
            }
            Tool::Step => {
                self.finish_text(window, cx);
                self.checkpoint();
                self.shapes.push(Annotation::Step {
                    at,
                    n: next_step(&self.shapes),
                    color: self.color(),
                    size: STEP_SIZES[self.stroke],
                });
                self.refresh(window, cx);
            }
            _ => {
                self.finish_text(window, cx);
                self.drag = Some(Drag::Draw { points: vec![at] });
            }
        }
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(slider) = self.sliding {
            if event.pressed_button == Some(MouseButton::Left) {
                self.slide(slider, event.position.x, window, cx);
            } else {
                self.sliding = None;
            }
            return;
        }
        if self.drag.is_none() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.mouse_up(window, cx);
            return;
        }
        let Some(at) = self.to_image(event.position) else {
            return;
        };
        let freehand = matches!(self.tool, Tool::Pen | Tool::Highlighter);
        match &mut self.drag {
            Some(Drag::Draw { points }) => {
                if freehand || points.len() < 2 {
                    points.push(at);
                } else {
                    *points.last_mut().unwrap() = at;
                }
            }
            Some(Drag::Move { to, .. }) => *to = at,
            None => {}
        }
        cx.notify();
    }

    fn mouse_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sliding = None;
        let Some(drag) = self.drag.take() else {
            return;
        };
        match drag {
            Drag::Move { index, from, to } => {
                let (dx, dy) = (to.x - from.x, to.y - from.y);
                if dx != 0.0 || dy != 0.0 {
                    self.checkpoint();
                    self.shapes[index].translate(dx, dy);
                    self.refresh(window, cx);
                }
            }
            Drag::Draw { points } if self.tool == Tool::Crop => {
                // A new crop can only shrink what is shown.
                self.crop_draft = crop_rect(&points).and_then(|r| self.clip_to_visible(r));
            }
            Drag::Draw { points } => {
                if let Some(shape) = shape_for(self.tool, self.color(), self.stroke, &points) {
                    self.checkpoint();
                    self.shapes.push(shape);
                    self.refresh(window, cx);
                }
            }
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let command = mods.control || mods.platform;
        if let Some(index) = self.editing
            && !command
            && let Some(Annotation::Text { text, .. }) = self.shapes.get_mut(index)
        {
            match key {
                "escape" => {
                    self.finish_text(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "enter" if !mods.shift => {
                    self.finish_text(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "enter" => text.push('\n'),
                "backspace" => {
                    text.pop();
                }
                _ => match &event.keystroke.key_char {
                    Some(typed) if !typed.chars().any(char::is_control) => text.push_str(typed),
                    _ => return,
                },
            }
            cx.stop_propagation();
            self.refresh(window, cx);
            return;
        }
        match key {
            "z" if command && mods.shift => self.redo(window, cx),
            "z" if command => self.undo(window, cx),
            "y" if command => self.redo(window, cx),
            "c" if command => self.copy(cx),
            "s" if command => self.save(cx),
            "delete" | "backspace" if !command => self.delete_selected(window, cx),
            "enter" if self.crop_draft.is_some() => self.apply_crop(window, cx),
            "escape" => {
                if self.drag.take().is_some()
                    || self.crop_draft.take().is_some()
                    || self.selected.take().is_some()
                {
                    cx.notify();
                } else {
                    window.remove_window();
                }
            }
            _ if !command && !mods.alt => match Tool::from_key(key) {
                Some(tool) => self.set_tool(tool, window, cx),
                None => return,
            },
            _ => return,
        }
        cx.stop_propagation();
    }

    fn slide(&mut self, slider: Slider, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let (track, max) = match slider {
            Slider::Padding => (self.padding_track.get(), PADDING_MAX),
            Slider::Radius => (self.radius_track.get(), RADIUS_MAX),
        };
        if track.size.width <= px(0.0) {
            return;
        }
        let fraction =
            (f32::from(x - track.origin.x) / f32::from(track.size.width)).clamp(0.0, 1.0);
        let value = (fraction * max as f32).round() as u32;
        let target = match slider {
            Slider::Padding => &mut self.beautify.padding,
            Slider::Radius => &mut self.beautify.radius,
        };
        if *target != value {
            *target = value;
            self.refresh(window, cx);
        }
    }

    fn set_backdrop(&mut self, backdrop: Backdrop, window: &mut Window, cx: &mut Context<Self>) {
        self.beautify.backdrop = backdrop;
        self.refresh(window, cx);
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(image) = self.rendered.clone() else {
            return;
        };
        // CF_HDROP needs a file; a temp copy keeps Copy from writing next to
        // the capture, which only Save should do.
        let dir = std::env::temp_dir().join("rapidcap-edited");
        let path = dir.join(
            edited_path(&self.path)
                .file_name()
                .map(PathBuf::from)
                .unwrap_or_else(|| "capture-edited.png".into()),
        );
        self.run(
            move || {
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                save_rendered(&image, &path).map_err(|e| e.to_string())?;
                write_clipboard(&SavedCapture {
                    path,
                    rgba: image.rgba,
                    width: image.width,
                    height: image.height,
                })
                .map_err(|e| e.to_string())?;
                Ok(t("Copied").to_string())
            },
            t("Could not copy"),
            cx,
        );
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(image) = self.rendered.clone() else {
            return;
        };
        let path = if self.overwrite {
            self.path.clone()
        } else {
            edited_path(&self.path)
        };
        self.run(
            move || {
                save_rendered(&image, &path).map_err(|e| e.to_string())?;
                Ok(t("Saved to {name}").replace("{name}", &file_name(&path)))
            },
            t("Could not save"),
            cx,
        );
    }

    /// Encode off the UI thread, then show the outcome in the status line.
    fn run(
        &mut self,
        job: impl FnOnce() -> Result<String, String> + Send + 'static,
        failed: &'static str,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_executor().spawn(async move { job() });
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let status = match task.await {
                Ok(done) => done,
                Err(error) => {
                    tracing::error!(%error, "{failed}");
                    format!("{failed}: {error}")
                }
            };
            let _ = this.update(cx, |this, cx| {
                // Another image was loaded meanwhile; this result is not about it.
                if this.generation != generation {
                    return;
                }
                this.status = Some(status.into());
                cx.notify();
            });
        })
        .detach();
    }
}

/// Undo entry: the shapes and the crop, the two things the editor undoes.
type Snapshot = (Vec<Annotation>, Option<[Point; 2]>);

/// Step badges count up from the highest number already placed.
fn next_step(shapes: &[Annotation]) -> u32 {
    shapes
        .iter()
        .filter_map(|shape| match shape {
            Annotation::Step { n, .. } => Some(*n),
            _ => None,
        })
        .max()
        .unwrap_or(0)
        + 1
}

/// The crop rect a drag draws, or none for a click.
fn crop_rect(points: &[Point]) -> Option<[Point; 2]> {
    let (a, b) = (*points.first()?, *points.last()?);
    ((b.x - a.x).abs() >= 2.0 && (b.y - a.y).abs() >= 2.0).then_some([a, b])
}

/// The annotation a finished drag makes, or none for a click that drew
/// nothing (a two-point shape with no size).
fn shape_for(tool: Tool, color: [u8; 3], stroke: usize, points: &[Point]) -> Option<Annotation> {
    let width = STROKES[stroke];
    let a = *points.first()?;
    let b = *points.last()?;
    let sized = (b.x - a.x).abs() >= 2.0 || (b.y - a.y).abs() >= 2.0;
    match tool {
        Tool::Pen => Some(Annotation::Pen {
            points: points.to_vec(),
            color,
            width,
        }),
        Tool::Highlighter => Some(Annotation::Highlighter {
            points: points.to_vec(),
            color,
            width: width * HIGHLIGHT_K,
        }),
        Tool::Arrow if sized => Some(Annotation::Arrow {
            from: a,
            to: b,
            color,
            width,
        }),
        Tool::Rect if sized => Some(Annotation::Rect { a, b, color, width }),
        Tool::Ellipse if sized => Some(Annotation::Ellipse { a, b, color, width }),
        Tool::Blur if sized => Some(Annotation::Pixelate { a, b }),
        Tool::Line if sized => Some(Annotation::Line {
            from: a,
            to: b,
            color,
            width,
        }),
        Tool::Spotlight if sized => Some(Annotation::Spotlight { a, b }),
        _ => None,
    }
}

/// Where a `w` x `h` picture sits inside `area`: centred, scaled down to fit,
/// never up. Returns the top-left and the scale.
fn fit(area: Bounds<Pixels>, w: u32, h: u32) -> (GPoint<Pixels>, f32) {
    let (aw, ah) = (f32::from(area.size.width), f32::from(area.size.height));
    let scale = (aw / w.max(1) as f32)
        .min(ah / h.max(1) as f32)
        .clamp(0.01, 1.0);
    let (dw, dh) = (w as f32 * scale, h as f32 * scale);
    (
        point(
            area.origin.x + px((aw - dw) / 2.0),
            area.origin.y + px((ah - dh) / 2.0),
        ),
        scale,
    )
}

fn hsla(color: [u8; 3], alpha: f32) -> Hsla {
    let mut c: Hsla = gpui::rgb(u32::from_be_bytes([0, color[0], color[1], color[2]])).into();
    c.a = alpha;
    c
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// What the area canvas paints, captured at render time.
struct Scene {
    shown: Option<Arc<RenderImage>>,
    size: (u32, u32),
    pad: f32,
    /// Source-pixel top-left of the shown picture (the crop corner).
    offset: Point,
    /// Crop being drawn or awaiting Enter, clipped to the picture.
    crop: Option<[Point; 2]>,
    live: Option<Annotation>,
    /// Image-pixel boxes to outline: the selection, a moved shape, a blur.
    boxes: Vec<(Point, Point)>,
}

fn paint_scene(bounds: Bounds<Pixels>, scene: Scene, window: &mut Window, cx: &mut App) {
    let Some(image) = scene.shown else {
        return;
    };
    let (origin, scale) = fit(bounds, scene.size.0, scene.size.1);
    let shown = Bounds::new(
        origin,
        size(
            px(scene.size.0 as f32 * scale),
            px(scene.size.1 as f32 * scale),
        ),
    );
    let _ = window.paint_image(shown, shown, Default::default(), image, 0, false);
    let map = |p: Point| {
        point(
            origin.x + px((p.x - scene.offset.x + scene.pad) * scale),
            origin.y + px((p.y - scene.offset.y + scene.pad) * scale),
        )
    };
    for (a, b) in scene.boxes {
        let min = map(Point::new(a.x.min(b.x), a.y.min(b.y)));
        let max = map(Point::new(a.x.max(b.x), a.y.max(b.y)));
        window.paint_quad(outline(
            Bounds::from_corners(min, max),
            theme::accent(),
            BorderStyle::Dashed,
        ));
    }
    if let Some([a, b]) = scene.crop {
        paint_crop(
            shown,
            Bounds::from_corners(map(a), map(b)),
            a,
            b,
            window,
            cx,
        );
    }
    let Some(live) = scene.live else {
        return;
    };
    let stroke = |points: &[Point], width: f32, color: Hsla, window: &mut Window| {
        let mut path = PathBuilder::stroke(px((width * scale).max(1.0)));
        for (i, p) in points.iter().enumerate() {
            if i == 0 {
                path.move_to(map(*p));
            } else {
                path.line_to(map(*p));
            }
        }
        if points.len() == 1 {
            path.line_to(map(Point::new(points[0].x + 0.5, points[0].y)));
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    };
    match live {
        Annotation::Pen {
            points,
            color,
            width,
        } => stroke(&points, width, hsla(color, 1.0), window),
        Annotation::Highlighter {
            points,
            color,
            width,
        } => stroke(&points, width, hsla(color, 0.45), window),
        Annotation::Arrow {
            from,
            to,
            color,
            width,
        } => {
            stroke(&[from, to], width, hsla(color, 1.0), window);
            let (dx, dy) = (to.x - from.x, to.y - from.y);
            let len = (dx * dx + dy * dy).sqrt().max(0.001);
            let (ux, uy) = (dx / len, dy / len);
            let head = (width * 4.0).max(10.0).min(len);
            let half = head * 0.55;
            let base = Point::new(to.x - ux * head, to.y - uy * head);
            let mut tip = PathBuilder::fill();
            tip.move_to(map(to));
            tip.line_to(map(Point::new(base.x - uy * half, base.y + ux * half)));
            tip.line_to(map(Point::new(base.x + uy * half, base.y - ux * half)));
            tip.close();
            if let Ok(path) = tip.build() {
                window.paint_path(path, hsla(color, 1.0));
            }
        }
        Annotation::Rect { a, b, color, width } => {
            let corners = [a, Point::new(b.x, a.y), b, Point::new(a.x, b.y), a];
            stroke(&corners, width, hsla(color, 1.0), window);
        }
        Annotation::Ellipse { a, b, color, width } => {
            let (cx, cy) = ((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
            let (rx, ry) = ((b.x - a.x).abs() / 2.0, (b.y - a.y).abs() / 2.0);
            let ring: Vec<Point> = (0..=48)
                .map(|i| {
                    let angle = i as f32 / 48.0 * std::f32::consts::TAU;
                    Point::new(cx + rx * angle.cos(), cy + ry * angle.sin())
                })
                .collect();
            stroke(&ring, width, hsla(color, 1.0), window);
        }
        Annotation::Line {
            from,
            to,
            color,
            width,
        } => stroke(&[from, to], width, hsla(color, 1.0), window),
        Annotation::Pixelate { .. }
        | Annotation::Text { .. }
        | Annotation::Step { .. }
        | Annotation::Spotlight { .. } => {}
    }
}

/// Crop preview: dim the picture outside `rect`, frame it in 1px white and
/// label it with its size in image pixels (`max` - `min`).
fn paint_crop(
    shown: Bounds<Pixels>,
    rect: Bounds<Pixels>,
    min: Point,
    max: Point,
    window: &mut Window,
    cx: &mut App,
) {
    let dim = gpui::black().opacity(0.5);
    let (l, t) = (shown.left(), shown.top());
    let (r, b) = (shown.right(), shown.bottom());
    for band in [
        Bounds::from_corners(point(l, t), point(r, rect.top())),
        Bounds::from_corners(point(l, rect.bottom()), point(r, b)),
        Bounds::from_corners(point(l, rect.top()), point(rect.left(), rect.bottom())),
        Bounds::from_corners(point(rect.right(), rect.top()), point(r, rect.bottom())),
    ] {
        if band.size.width > px(0.0) && band.size.height > px(0.0) {
            window.paint_quad(gpui::fill(band, dim));
        }
    }
    window.paint_quad(outline(rect, gpui::white(), BorderStyle::Solid));
    let label: SharedString = format!(
        "{} x {}",
        (max.x - min.x).round() as u32,
        (max.y - min.y).round() as u32
    )
    .into();
    let font_size = px(theme::TEXT_CAPTION);
    let run = TextRun {
        len: label.len(),
        font: window.text_style().font(),
        color: gpui::white(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(label, font_size, &[run], None);
    let line_height = font_size * 1.4;
    let (pad_x, pad_y) = (px(6.0), px(2.0));
    let pill_h = line_height + pad_y * 2.0;
    // Under the rect when it fits, else inside its top-left corner.
    let y = if rect.bottom() + px(4.0) + pill_h <= b {
        rect.bottom() + px(4.0)
    } else {
        rect.top() + px(4.0)
    };
    let pill = Bounds::new(
        point(rect.left(), y),
        size(line.width + pad_x * 2.0, pill_h),
    );
    window.paint_quad(gpui::fill(pill, dim).corner_radii(px(4.0)));
    let _ = line.paint(
        point(pill.left() + pad_x, pill.top() + pad_y),
        line_height,
        gpui::TextAlign::Left,
        None,
        window,
        cx,
    );
}

impl EditorView {
    fn scene(&self) -> Scene {
        let mut boxes = Vec::new();
        let mut live = None;
        match &self.drag {
            Some(Drag::Draw { points }) => {
                live = shape_for(self.tool, self.color(), self.stroke, points).or_else(|| {
                    // Not big enough to keep yet, but still worth showing.
                    matches!(
                        self.tool,
                        Tool::Arrow | Tool::Rect | Tool::Ellipse | Tool::Line
                    )
                    .then(|| Annotation::Pen {
                        points: points.clone(),
                        color: self.color(),
                        width: STROKES[self.stroke],
                    })
                });
                if let Some(Annotation::Pixelate { a, b } | Annotation::Spotlight { a, b }) = &live
                {
                    boxes.push((*a, *b));
                }
            }
            Some(Drag::Move { index, from, to }) => {
                if let Some(shape) = self.shapes.get(*index) {
                    let (min, max) = shape.bounds(FONT);
                    let (dx, dy) = (to.x - from.x, to.y - from.y);
                    boxes.push((
                        Point::new(min.x + dx, min.y + dy),
                        Point::new(max.x + dx, max.y + dy),
                    ));
                }
            }
            None => {
                if let Some(shape) = self.selected.and_then(|i| self.shapes.get(i)) {
                    let (min, mut max) = shape.bounds(FONT);
                    if self.editing.is_some() {
                        // An empty text box still needs a visible caret area.
                        max.x = max.x.max(min.x + 8.0);
                    }
                    boxes.push((min, max));
                }
            }
        }
        let crop = match &self.drag {
            Some(Drag::Draw { points }) if self.tool == Tool::Crop => {
                match (points.first(), points.last()) {
                    (Some(a), Some(b)) => self.clip_to_visible([*a, *b]),
                    _ => None,
                }
            }
            _ => self.crop_draft,
        };
        Scene {
            shown: self.shown.clone(),
            size: self
                .rendered
                .as_ref()
                .map_or((1, 1), |r| (r.width, r.height)),
            pad: self.beautify.effective_padding() as f32,
            offset: self.crop_offset(),
            crop,
            live,
            boxes,
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tools = Tool::ALL
            .into_iter()
            .fold(segmented("editor-tools"), |row, tool| {
                row.child(
                    tool_button(
                        tool.id(),
                        tool.icon(),
                        tool.label(),
                        tool.key().to_uppercase().into(),
                        self.tool == tool,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| this.set_tool(tool, window, cx),
                    )),
                )
            });
        let colors = COLORS.iter().enumerate().fold(
            div().flex().items_center().gap(theme::u(4.0)),
            |row, (index, color)| {
                row.child(
                    div()
                        .id(COLOR_IDS[index])
                        .size(theme::u(SWATCH))
                        .rounded(theme::u(theme::RADIUS_PILL))
                        .bg(hsla(*color, 1.0))
                        .border(theme::u(if self.color == index { 2.0 } else { 1.0 }))
                        .border_color(if self.color == index {
                            theme::accent()
                        } else {
                            theme::glass_edge()
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.color = index;
                            if let Some(i) = this.editing
                                && let Some(Annotation::Text { color, .. }) = this.shapes.get_mut(i)
                            {
                                *color = COLORS[index];
                                this.refresh(window, cx);
                            }
                            cx.notify();
                        })),
                )
            },
        );
        let strokes =
            STROKES
                .iter()
                .enumerate()
                .fold(segmented("editor-strokes"), |row, (index, width)| {
                    row.child(
                        segment(STROKE_IDS[index], "", self.stroke == index)
                            .w(theme::u(theme::SEG_H))
                            .px(theme::u(0.0))
                            .child(
                                div()
                                    .size(theme::u(width + 2.0))
                                    .rounded(theme::u(theme::RADIUS_PILL))
                                    .bg(if self.stroke == index {
                                        gpui::white()
                                    } else {
                                        theme::text_secondary()
                                    }),
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.stroke = index;
                                cx.notify();
                            })),
                    )
                });
        // Narrow windows wrap the edit groups to a second row; Copy/Save stay
        // pinned in their own non-shrinking group so they are never clipped.
        let edits = div()
            .flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(theme::u(theme::GAP_PANEL))
            .child(tools)
            .child(colors)
            .child(strokes)
            .child(
                tool_button("editor-undo", Icon::Undo, t("Undo"), "Ctrl+Z".into(), false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.undo(window, cx)),
                ),
            )
            .child(
                tool_button(
                    "editor-redo",
                    Icon::Redo,
                    t("Redo"),
                    "Ctrl+Shift+Z".into(),
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.redo(window, cx))),
            );
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::u(theme::GAP_PANEL))
            .child(edits)
            .child(
                action_button("editor-copy", t("Copy"), false)
                    .aria_keyshortcuts("Control+C")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy(cx))),
            )
            .child(
                action_button("editor-save", t("Save"), false)
                    .aria_keyshortcuts("Control+S")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
            )
    }

    fn slider(
        &self,
        id: &'static str,
        which: Slider,
        value: u32,
        max: u32,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let track = match which {
            Slider::Padding => self.padding_track.clone(),
            Slider::Radius => self.radius_track.clone(),
        };
        let fraction = value as f32 / max as f32;
        // Disabled: the whole slider at 40%, like its label and value.
        let alpha = if enabled { 1.0 } else { 0.4 };
        div()
            .id(id)
            .relative()
            .w(theme::u(SLIDER_W))
            .h(theme::u(16.0))
            .when(enabled, |slider| slider.cursor_pointer())
            .child(
                canvas(move |bounds, _, _| track.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(theme::u(6.5))
                    .h(theme::u(3.0))
                    .rounded(theme::u(theme::RADIUS_PILL))
                    .bg(theme::bg_track().opacity(alpha))
                    .child(
                        div()
                            .h_full()
                            .w(gpui::relative(fraction))
                            .rounded(theme::u(theme::RADIUS_PILL))
                            .bg(theme::accent().opacity(alpha)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .top(theme::u(3.0))
                    .left(gpui::relative(fraction))
                    .ml(theme::u(-5.0))
                    .size(theme::u(10.0))
                    .rounded(theme::u(theme::RADIUS_PILL))
                    .bg(theme::text_primary().opacity(alpha)),
            )
            .when(enabled, |slider| {
                slider.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.sliding = Some(which);
                        this.slide(which, event.position.x, window, cx);
                    }),
                )
            })
    }

    fn beautify_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        const BACKDROP_IDS: [&str; 4] = [
            "editor-gradient-0",
            "editor-gradient-1",
            "editor-gradient-2",
            "editor-gradient-3",
        ];
        let current = self.beautify.backdrop;
        let swatch = |id: &'static str, selected: bool| {
            div()
                .id(id)
                .size(theme::u(SWATCH + 2.0))
                .rounded(theme::u(5.0))
                .border(theme::u(if selected { 2.0 } else { 1.0 }))
                .border_color(if selected {
                    theme::accent()
                } else {
                    theme::glass_edge()
                })
                .cursor_pointer()
        };
        let mut backdrops = div().flex().items_center().gap(theme::u(4.0)).child(
            segment("editor-backdrop-none", t("None"), current == Backdrop::None).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.set_backdrop(Backdrop::None, window, cx)
                }),
            ),
        );
        for (index, (from, to)) in GRADIENTS.iter().enumerate() {
            backdrops = backdrops.child(
                swatch(BACKDROP_IDS[index], current == Backdrop::Gradient(index))
                    .bg(linear_gradient(
                        135.0,
                        linear_color_stop(hsla(*from, 1.0), 0.0),
                        linear_color_stop(hsla(*to, 1.0), 1.0),
                    ))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.set_backdrop(Backdrop::Gradient(index), window, cx)
                    })),
            );
        }
        backdrops = backdrops.child(
            swatch("editor-backdrop-solid", current == Backdrop::Solid)
                .bg(hsla(SOLID, 1.0))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.set_backdrop(Backdrop::Solid, window, cx)
                })),
        );
        let framed = current != Backdrop::None;
        const DIM: f32 = 0.4;
        let label = |text: &'static str| {
            div()
                .flex_none()
                .text_size(theme::u(theme::TEXT_CAPTION))
                .text_color(theme::text_secondary())
                .child(text)
        };
        let frame_label = |text: &'static str| {
            div()
                .flex_none()
                .text_size(theme::u(theme::TEXT_CAPTION))
                .text_color(if framed {
                    theme::text_secondary()
                } else {
                    theme::text_muted().opacity(DIM)
                })
                .child(text)
        };
        let number = |value: u32| {
            div()
                .flex_none()
                .w(theme::u(26.0))
                .text_size(theme::u(theme::TEXT_CAPTION))
                .text_color(theme::text_muted().opacity(if framed { 1.0 } else { DIM }))
                .child(value.to_string())
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::u(theme::GAP_PANEL))
            .child(label(t("Background")))
            .child(backdrops)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::u(theme::GAP_PANEL))
                    // No background, no frame: these do nothing, so the whole
                    // group (labels, sliders, values, toggle) draws at 40% and
                    // takes no input. Each part dims its own colours.
                    .child(frame_label(t("Padding")))
                    .child(self.slider(
                        "editor-padding",
                        Slider::Padding,
                        self.beautify.padding,
                        PADDING_MAX,
                        framed,
                        cx,
                    ))
                    .child(number(self.beautify.padding))
                    .child(frame_label(t("Corners")))
                    .child(self.slider(
                        "editor-radius",
                        Slider::Radius,
                        self.beautify.radius,
                        RADIUS_MAX,
                        framed,
                        cx,
                    ))
                    .child(number(self.beautify.radius))
                    .child(frame_label(t("Shadow")))
                    .child(
                        toggle_enabled("editor-shadow", t("Shadow"), self.beautify.shadow, framed)
                            .when(framed, |toggle| {
                                toggle.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.beautify.shadow = !this.beautify.shadow;
                                    this.refresh(window, cx);
                                }))
                            }),
                    ),
            )
            .child(div().flex_1())
            .children(self.status.clone().map(|status| {
                div()
                    .flex_none()
                    .max_w(theme::u(220.0))
                    .truncate()
                    .text_size(theme::u(theme::TEXT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(status)
            }))
            .child(label(t("Overwrite original")))
            .child(
                toggle("editor-overwrite", t("Overwrite original"), self.overwrite).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.overwrite = !this.overwrite;
                        cx.notify();
                    }),
                ),
            )
    }
}

/// A 28px icon-only tool slot: accent fill when selected, the name and key
/// letter as its tooltip and accessible label.
fn tool_button(
    id: &'static str,
    icon: Icon,
    label: &'static str,
    key: SharedString,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    let tip: SharedString = format!("{label} ({key})").into();
    div()
        .id(id)
        .accessibility_id(id)
        .focusable()
        .tab_stop(true)
        .map(|slot| {
            if id.starts_with("editor-tool-") {
                slot.role(gpui::Role::RadioButton)
                    .aria_toggled(if selected {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
            } else {
                slot.role(gpui::Role::Button)
            }
        })
        .aria_label(label)
        .aria_keyshortcuts(key)
        .flex_none()
        .size(theme::u(28.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::u(theme::RADIUS_PILL))
        .cursor_pointer()
        .focus_visible(|style| style.shadow(theme::focus_ring(theme::bg_card(), 2.0)))
        .when(!selected, |slot| {
            slot.hover(|style| style.bg(theme::glass_hover()))
                .active(|style| style.bg(theme::glass_pressed()))
        })
        .when(selected, |slot| slot.bg(theme::accent()))
        .child(icon.element(
            theme::u(16.0),
            if selected {
                gpui::white()
            } else {
                theme::text_secondary()
            },
        ))
        .tooltip(move |_, cx| {
            let tip = tip.clone();
            cx.new(|_| Tip(tip)).into()
        })
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(theme::u(6.0))
            .py(theme::u(3.0))
            .rounded(theme::u(6.0))
            .bg(theme::bg_titlebar())
            .border(theme::u(theme::BORDER))
            .border_color(theme::glass_edge())
            .text_size(theme::u(theme::TEXT_CAPTION))
            .text_color(theme::text_primary())
            .child(self.0.clone())
    }
}

impl Render for EditorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let area = self.area.clone();
        let scene = self.scene();
        let cursor_crosshair = self.tool != Tool::Select;
        theme::ui_text(div())
            .key_context("RapidCapEditor")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, window, cx| this.mouse_up(window, cx)),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_body())
            .text_color(theme::text_primary())
            // Visible title is the file name; the OS title keeps " - Editor"
            // for the test driver (see `set_window_title`).
            .child(window_titlebar(file_name(&self.path)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .pt(theme::u(theme::SPACE_8))
                    .px(theme::u(theme::SPACE_12))
                    .pb(theme::u(theme::SPACE_12))
                    .gap(theme::u(theme::SPACE_8))
                    .child(self.toolbar(cx))
                    .child(
                        div()
                            .id("editor-canvas")
                            .flex_1()
                            .min_h_0()
                            .rounded(theme::u(theme::RADIUS))
                            .bg(theme::bg_well())
                            .overflow_hidden()
                            .when(cursor_crosshair, |el| el.cursor_crosshair())
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                            .child(
                                canvas(
                                    move |bounds, _, _| {
                                        area.set(bounds);
                                        scene
                                    },
                                    |bounds, scene, window, cx| {
                                        paint_scene(bounds, scene, window, cx)
                                    },
                                )
                                .size_full(),
                            ),
                    )
                    .child(self.beautify_row(cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_centres_and_never_upscales() {
        let area = Bounds::new(point(px(10.0), px(20.0)), size(px(400.0), px(300.0)));
        let (origin, scale) = fit(area, 200, 100);
        assert_eq!(scale, 1.0);
        assert_eq!(origin, point(px(110.0), px(120.0)));
        let (origin, scale) = fit(area, 800, 300);
        assert_eq!(scale, 0.5);
        assert_eq!(origin, point(px(10.0), px(95.0)));
    }

    #[test]
    fn every_tool_has_its_own_key() {
        for tool in Tool::ALL {
            assert_eq!(Tool::from_key(tool.key()), Some(tool));
        }
    }

    #[test]
    fn steps_count_up_from_the_highest() {
        let step = |n| Annotation::Step {
            at: Point::new(0.0, 0.0),
            n,
            color: COLORS[0],
            size: STEP_SIZES[1],
        };
        assert_eq!(next_step(&[]), 1);
        assert_eq!(next_step(&[step(1), step(5), step(2)]), 6);
    }

    #[test]
    fn a_click_without_drag_makes_no_box_shape() {
        let p = Point::new(5.0, 5.0);
        let red = COLORS[0];
        for tool in [
            Tool::Arrow,
            Tool::Rect,
            Tool::Ellipse,
            Tool::Blur,
            Tool::Line,
            Tool::Spotlight,
            Tool::Crop,
        ] {
            assert_eq!(shape_for(tool, red, 1, &[p, p]), None, "{tool:?}");
        }
        assert_eq!(crop_rect(&[p, Point::new(40.0, 6.0)]), None);
        assert!(shape_for(Tool::Pen, red, 1, &[p]).is_some());
        let Some(Annotation::Highlighter { width, .. }) =
            shape_for(Tool::Highlighter, red, 1, &[p])
        else {
            panic!("highlighter")
        };
        assert_eq!(width, STROKES[1] * HIGHLIGHT_K);
    }

    #[test]
    fn the_bundled_font_draws_text() {
        let (w, h) = rapidcap_capture::text_extent(FONT, "Hi", 20.0);
        assert!(w > 10.0 && h >= 20.0, "{w}x{h}");
        let white = vec![255u8; 60 * 30 * 4];
        let shapes = [Annotation::Text {
            at: Point::new(2.0, 2.0),
            text: "Hi".into(),
            color: [0, 0, 0],
            size: 20.0,
        }];
        let r = render(&white, 60, 30, &shapes, &Beautify::default(), FONT).unwrap();
        assert!(
            r.rgba.as_chunks::<4>().0.iter().any(|px| px[0] < 64),
            "no ink"
        );
    }
}
