//! Screenshot annotations and the "beautify" frame, drawn into pixels.
//!
//! The editor keeps a vector list of [`Annotation`]s and calls [`render`] for
//! both what it shows and what it exports, so the saved PNG is exactly the
//! picture on screen. Coordinates are image pixels, origin top-left. The frame
//! (padding, radius, shadow) applies only with a backdrop, so an untouched
//! editor exports the plain image.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, IntSize, LineCap, LineJoin, LinearGradient, Mask,
    Paint, PathBuilder, Pixmap, PixmapPaint, Point as SkPoint, Rect, Shader, SpreadMode, Stroke,
    Transform,
};

use serde::{Deserialize, Serialize};

use crate::settings::write_atomic;

/// Side of a pixelate block, in image pixels.
pub const PIXEL_BLOCK: u32 = 12;

/// Gradient backdrops, as (top-left, bottom-right) RGB.
pub const GRADIENTS: [([u8; 3], [u8; 3]); 4] = [
    ([0x4f, 0x46, 0xe5], [0xdb, 0x27, 0x77]),
    ([0x0e, 0xa5, 0xe9], [0x25, 0x63, 0xeb]),
    ([0x10, 0xb9, 0x81], [0x0d, 0x94, 0x88]),
    ([0xf5, 0x9e, 0x0b], [0xef, 0x44, 0x44]),
];

/// The one solid backdrop: a light neutral that suits dark and light captures.
pub const SOLID: [u8; 3] = [0xe5, 0xe7, 0xeb];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// JSON: `{"kind":"arrow","from":{"x":1,"y":2},...}`, colours `[r,g,b]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Annotation {
    Pen {
        points: Vec<Point>,
        color: [u8; 3],
        width: f32,
    },
    /// Multiplied over the image, so dark text under it stays readable.
    Highlighter {
        points: Vec<Point>,
        color: [u8; 3],
        width: f32,
    },
    Arrow {
        from: Point,
        to: Point,
        color: [u8; 3],
        width: f32,
    },
    Rect {
        a: Point,
        b: Point,
        color: [u8; 3],
        width: f32,
    },
    Ellipse {
        a: Point,
        b: Point,
        color: [u8; 3],
        width: f32,
    },
    /// `at` is the top-left of the first line.
    Text {
        at: Point,
        text: String,
        color: [u8; 3],
        size: f32,
    },
    Pixelate {
        a: Point,
        b: Point,
    },
    /// Straight line with round caps.
    Line {
        from: Point,
        to: Point,
        color: [u8; 3],
        width: f32,
    },
    /// Numbered badge: filled circle of diameter `size` centred on `at`.
    Step {
        at: Point,
        n: u32,
        color: [u8; 3],
        size: f32,
    },
    /// Dims everything outside the rect with 50% black.
    Spotlight {
        a: Point,
        b: Point,
    },
}

impl Annotation {
    /// Axis-aligned bounds `(min, max)`, including stroke width.
    pub fn bounds(&self, font: &[u8]) -> (Point, Point) {
        let span = |points: &[Point], pad: f32| {
            let mut min = Point::new(f32::MAX, f32::MAX);
            let mut max = Point::new(f32::MIN, f32::MIN);
            for p in points {
                min = Point::new(min.x.min(p.x), min.y.min(p.y));
                max = Point::new(max.x.max(p.x), max.y.max(p.y));
            }
            (
                Point::new(min.x - pad, min.y - pad),
                Point::new(max.x + pad, max.y + pad),
            )
        };
        match self {
            Self::Pen { points, width, .. } | Self::Highlighter { points, width, .. } => {
                span(points, width / 2.0)
            }
            Self::Arrow {
                from, to, width, ..
            } => span(&[*from, *to], width * 2.5),
            Self::Line {
                from, to, width, ..
            } => span(&[*from, *to], width / 2.0),
            Self::Step { at, size, .. } => span(&[*at], size / 2.0),
            Self::Spotlight { a, b } => span(&[*a, *b], 0.0),
            Self::Rect { a, b, width, .. } | Self::Ellipse { a, b, width, .. } => {
                span(&[*a, *b], width / 2.0)
            }
            Self::Pixelate { a, b } => span(&[*a, *b], 0.0),
            Self::Text { at, text, size, .. } => {
                let (w, h) = text_extent(font, text, *size);
                span(&[*at, Point::new(at.x + w, at.y + h)], 0.0)
            }
        }
    }

    /// Move by `(dx, dy)` image pixels.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        let shift = |p: &mut Point| {
            p.x += dx;
            p.y += dy;
        };
        match self {
            Self::Pen { points, .. } | Self::Highlighter { points, .. } => {
                points.iter_mut().for_each(shift)
            }
            Self::Arrow { from, to, .. } | Self::Line { from, to, .. } => {
                shift(from);
                shift(to);
            }
            Self::Rect { a, b, .. }
            | Self::Ellipse { a, b, .. }
            | Self::Pixelate { a, b }
            | Self::Spotlight { a, b } => {
                shift(a);
                shift(b);
            }
            Self::Text { at, .. } | Self::Step { at, .. } => shift(at),
        }
    }
}

/// JSON: `{"kind":"none"}` | `{"kind":"gradient","index":n}` | `{"kind":"solid"}`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(from = "BackdropJson", into = "BackdropJson")]
pub enum Backdrop {
    None,
    /// Index into [`GRADIENTS`].
    Gradient(usize),
    Solid,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum BackdropJson {
    None,
    Gradient { index: usize },
    Solid,
}

impl From<BackdropJson> for Backdrop {
    fn from(json: BackdropJson) -> Self {
        match json {
            BackdropJson::None => Self::None,
            BackdropJson::Gradient { index } => Self::Gradient(index),
            BackdropJson::Solid => Self::Solid,
        }
    }
}

impl From<Backdrop> for BackdropJson {
    fn from(backdrop: Backdrop) -> Self {
        match backdrop {
            Backdrop::None => Self::None,
            Backdrop::Gradient(index) => Self::Gradient { index },
            Backdrop::Solid => Self::Solid,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Beautify {
    pub backdrop: Backdrop,
    /// 0-128 px around the image.
    pub padding: u32,
    /// 0-32 px image corner radius.
    pub radius: u32,
    pub shadow: bool,
    /// Two corners in source pixels; applied after annotations, before the
    /// frame. Clamped to the image; an empty rect means no crop.
    pub crop: Option<[Point; 2]>,
}

impl Default for Beautify {
    fn default() -> Self {
        Self {
            backdrop: Backdrop::None,
            padding: 48,
            radius: 12,
            shadow: true,
            crop: None,
        }
    }
}

impl Beautify {
    /// Padding actually applied: with no backdrop the whole frame is off.
    pub fn effective_padding(&self) -> u32 {
        if self.backdrop == Backdrop::None {
            0
        } else {
            self.padding.min(128)
        }
    }
}

/// A rendered picture, straight (not premultiplied) RGBA.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rendered {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug)]
pub struct AnnotateError(String);

impl fmt::Display for AnnotateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AnnotateError {}

/// Draw `annotations` over `rgba` (straight RGBA, `width` x `height`), then
/// frame it per `beautify`. `font` is a TrueType/OpenType file for text.
pub fn render(
    rgba: &[u8],
    width: u32,
    height: u32,
    annotations: &[Annotation],
    beautify: &Beautify,
    font: &[u8],
) -> Result<Rendered, AnnotateError> {
    let size = IntSize::from_wh(width, height)
        .filter(|_| rgba.len() == width as usize * height as usize * 4)
        .ok_or_else(|| AnnotateError(format!("bad image buffer {width}x{height}")))?;
    let mut premultiplied = rgba.to_vec();
    for px in premultiplied.as_chunks_mut::<4>().0 {
        let a = u16::from(px[3]);
        if a < 255 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
    let mut canvas = Pixmap::from_vec(premultiplied, size)
        .ok_or_else(|| AnnotateError("could not allocate canvas".into()))?;
    // Spotlights dim the image only: every other annotation draws on top,
    // whatever its place in the list.
    let (spots, marks): (Vec<_>, Vec<_>) = annotations
        .iter()
        .partition(|a| matches!(a, Annotation::Spotlight { .. }));
    for annotation in spots.into_iter().chain(marks) {
        draw(&mut canvas, annotation, font);
    }
    if let Some(cropped) = beautify.crop.and_then(|[a, b]| crop(&canvas, a, b)) {
        canvas = cropped;
    }
    let framed = frame(canvas, beautify)?;
    Ok(Rendered {
        width: framed.width(),
        height: framed.height(),
        rgba: framed
            .pixels()
            .iter()
            .flat_map(|px| {
                let c = px.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect(),
    })
}

fn paint(color: [u8; 3]) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color[0], color[1], color[2], 255);
    paint.anti_alias = true;
    paint
}

fn round_stroke(width: f32) -> Stroke {
    Stroke {
        width: width.max(0.5),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    }
}

fn rect(a: Point, b: Point) -> Option<Rect> {
    Rect::from_ltrb(a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y))
}

fn polyline(points: &[Point]) -> Option<tiny_skia::Path> {
    let (first, rest) = points.split_first()?;
    let mut builder = PathBuilder::new();
    builder.move_to(first.x, first.y);
    if rest.is_empty() {
        // A click with no drag still leaves a dot.
        builder.line_to(first.x + 0.01, first.y);
    }
    for p in rest {
        builder.line_to(p.x, p.y);
    }
    builder.finish()
}

fn draw(canvas: &mut Pixmap, annotation: &Annotation, font: &[u8]) {
    let id = Transform::identity();
    match annotation {
        Annotation::Pen {
            points,
            color,
            width,
        } => {
            if let Some(path) = polyline(points) {
                canvas.stroke_path(&path, &paint(*color), &round_stroke(*width), id, None);
            }
        }
        Annotation::Highlighter {
            points,
            color,
            width,
        } => {
            if let Some(path) = polyline(points) {
                let mut paint = paint(*color);
                paint.blend_mode = BlendMode::Multiply;
                let stroke = Stroke {
                    line_cap: LineCap::Square,
                    ..round_stroke(*width)
                };
                canvas.stroke_path(&path, &paint, &stroke, id, None);
            }
        }
        Annotation::Arrow {
            from,
            to,
            color,
            width,
        } => {
            let (dx, dy) = (to.x - from.x, to.y - from.y);
            let len = (dx * dx + dy * dy).sqrt();
            if len < 0.5 {
                return;
            }
            let (ux, uy) = (dx / len, dy / len);
            let head = (width * 4.0).max(10.0).min(len);
            let base = Point::new(to.x - ux * head, to.y - uy * head);
            let half = head * 0.55;
            let mut shaft = PathBuilder::new();
            shaft.move_to(from.x, from.y);
            // Stop inside the head so the round cap does not poke past the tip.
            shaft.line_to(base.x + ux * head * 0.3, base.y + uy * head * 0.3);
            if let Some(path) = shaft.finish() {
                canvas.stroke_path(&path, &paint(*color), &round_stroke(*width), id, None);
            }
            let mut tip = PathBuilder::new();
            tip.move_to(to.x, to.y);
            tip.line_to(base.x - uy * half, base.y + ux * half);
            tip.line_to(base.x + uy * half, base.y - ux * half);
            tip.close();
            if let Some(path) = tip.finish() {
                canvas.fill_path(&path, &paint(*color), FillRule::Winding, id, None);
            }
        }
        Annotation::Rect { a, b, color, width } => {
            if let Some(r) = rect(*a, *b) {
                let path = PathBuilder::from_rect(r);
                let stroke = Stroke {
                    line_join: LineJoin::Miter,
                    ..round_stroke(*width)
                };
                canvas.stroke_path(&path, &paint(*color), &stroke, id, None);
            }
        }
        Annotation::Ellipse { a, b, color, width } => {
            if let Some(path) = rect(*a, *b).and_then(PathBuilder::from_oval) {
                canvas.stroke_path(&path, &paint(*color), &round_stroke(*width), id, None);
            }
        }
        Annotation::Text {
            at,
            text,
            color,
            size,
        } => {
            if let Some(path) = text_path(font, text, *at, *size) {
                canvas.fill_path(&path, &paint(*color), FillRule::Winding, id, None);
            }
        }
        Annotation::Pixelate { a, b } => pixelate(canvas, *a, *b, PIXEL_BLOCK),
        Annotation::Line {
            from,
            to,
            color,
            width,
        } => {
            if let Some(path) = polyline(&[*from, *to]) {
                canvas.stroke_path(&path, &paint(*color), &round_stroke(*width), id, None);
            }
        }
        Annotation::Step { at, n, color, size } => {
            let radius = (size / 2.0).max(1.0);
            if let Some(circle) = PathBuilder::from_circle(at.x, at.y, radius) {
                canvas.fill_path(&circle, &paint(*color), FillRule::Winding, id, None);
            }
            let label = n.to_string();
            let text_size = radius * 1.1;
            let (w, h) = text_extent(font, &label, text_size);
            let origin = Point::new(at.x - w / 2.0, at.y - h / 2.0);
            if let Some(path) = text_path(font, &label, origin, text_size) {
                let white = paint([255, 255, 255]);
                canvas.fill_path(&path, &white, FillRule::Winding, id, None);
                // A thin outline in the same white makes the digits bold.
                let bold = Stroke {
                    width: text_size * 0.06,
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                };
                canvas.stroke_path(&path, &white, &bold, id, None);
            }
        }
        Annotation::Spotlight { a, b } => spotlight(canvas, *a, *b),
    }
}

/// Darken every pixel outside the rect by half.
fn spotlight(canvas: &mut Pixmap, a: Point, b: Point) {
    let full = Rect::from_xywh(0.0, 0.0, canvas.width() as f32, canvas.height() as f32);
    let (Some(full), Some(hole)) = (full, rect(a, b)) else {
        return;
    };
    let mut builder = PathBuilder::new();
    builder.push_rect(full);
    builder.push_rect(hole);
    let Some(path) = builder.finish() else {
        return;
    };
    let mut dim = Paint::default();
    dim.set_color_rgba8(0, 0, 0, 128);
    canvas.fill_path(&path, &dim, FillRule::EvenOdd, Transform::identity(), None);
}

/// The pixel rect `[left, top, right, bottom]` a crop keeps from a
/// `width` x `height` image: rounded, clamped, `None` when empty.
pub fn crop_bounds(crop: [Point; 2], width: u32, height: u32) -> Option<[u32; 4]> {
    let [a, b] = crop;
    let (w, h) = (width as f32, height as f32);
    let x0 = a.x.min(b.x).round().clamp(0.0, w) as u32;
    let y0 = a.y.min(b.y).round().clamp(0.0, h) as u32;
    let x1 = a.x.max(b.x).round().clamp(0.0, w) as u32;
    let y1 = a.y.max(b.y).round().clamp(0.0, h) as u32;
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

/// The `a`-`b` part of `canvas`, clamped to it; `None` when empty.
fn crop(canvas: &Pixmap, a: Point, b: Point) -> Option<Pixmap> {
    let [x0, y0, x1, y1] = crop_bounds([a, b], canvas.width(), canvas.height())?;
    canvas.clone_rect(tiny_skia::IntRect::from_ltrb(
        x0 as i32, y0 as i32, x1 as i32, y1 as i32,
    )?)
}

/// Replace every `block` x `block` cell inside the rect with its average.
/// Cells are aligned to the rect's corner so a small rect still blurs.
fn pixelate(canvas: &mut Pixmap, a: Point, b: Point, block: u32) {
    let (w, h) = (canvas.width() as i64, canvas.height() as i64);
    let x0 = (a.x.min(b.x).floor() as i64).clamp(0, w);
    let y0 = (a.y.min(b.y).floor() as i64).clamp(0, h);
    let x1 = (a.x.max(b.x).ceil() as i64).clamp(0, w);
    let y1 = (a.y.max(b.y).ceil() as i64).clamp(0, h);
    let block = i64::from(block.max(1));
    let data = canvas.data_mut();
    let mut by = y0;
    while by < y1 {
        let ey = (by + block).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let ex = (bx + block).min(x1);
            let mut sum = [0u64; 4];
            for y in by..ey {
                for x in bx..ex {
                    let i = ((y * w + x) * 4) as usize;
                    for c in 0..4 {
                        sum[c] += u64::from(data[i + c]);
                    }
                }
            }
            let n = ((ey - by) * (ex - bx)) as u64;
            let avg = sum.map(|s| ((s + n / 2) / n) as u8);
            for y in by..ey {
                for x in bx..ex {
                    let i = ((y * w + x) * 4) as usize;
                    data[i..i + 4].copy_from_slice(&avg);
                }
            }
            bx = ex;
        }
        by = ey;
    }
}

struct Outline<'a> {
    builder: &'a mut PathBuilder,
    x: f32,
    baseline: f32,
    scale: f32,
}

impl Outline<'_> {
    fn map(&self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x * self.scale, self.baseline - y * self.scale)
    }
}

impl ttf_parser::OutlineBuilder for Outline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.map(x, y);
        self.builder.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.map(x, y);
        self.builder.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (x1, y1) = self.map(x1, y1);
        let (x, y) = self.map(x, y);
        self.builder.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (x1, y1) = self.map(x1, y1);
        let (x2, y2) = self.map(x2, y2);
        let (x, y) = self.map(x, y);
        self.builder.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.builder.close();
    }
}

const LINE_HEIGHT: f32 = 1.25;

/// Width and height of `text` at `size` px, lines split on `\n`.
pub fn text_extent(font: &[u8], text: &str, size: f32) -> (f32, f32) {
    let lines = text.split('\n').count().max(1) as f32;
    let height = lines * size * LINE_HEIGHT;
    let Ok(face) = ttf_parser::Face::parse(font, 0) else {
        return (0.0, height);
    };
    let scale = size / f32::from(face.units_per_em());
    let width = text
        .split('\n')
        .map(|line| {
            line.chars()
                .filter_map(|c| face.glyph_index(c))
                .filter_map(|g| face.glyph_hor_advance(g))
                .map(|a| f32::from(a) * scale)
                .sum::<f32>()
        })
        .fold(0.0, f32::max);
    (width, height)
}

fn text_path(font: &[u8], text: &str, at: Point, size: f32) -> Option<tiny_skia::Path> {
    let face = ttf_parser::Face::parse(font, 0).ok()?;
    let scale = size / f32::from(face.units_per_em());
    let ascent = f32::from(face.ascender()) * scale;
    // Centre the ascender in the line box.
    let lead = (size * LINE_HEIGHT - size) / 2.0;
    let mut builder = PathBuilder::new();
    for (row, line) in text.split('\n').enumerate() {
        let baseline = at.y + row as f32 * size * LINE_HEIGHT + lead + ascent.min(size);
        let mut x = at.x;
        for c in line.chars() {
            let Some(glyph) = face.glyph_index(c) else {
                continue;
            };
            let mut outline = Outline {
                builder: &mut builder,
                x,
                baseline,
                scale,
            };
            face.outline_glyph(glyph, &mut outline);
            x += f32::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * scale;
        }
    }
    builder.finish()
}

fn rounded_rect(r: Rect, radius: f32) -> Option<tiny_skia::Path> {
    let radius = radius.min(r.width() / 2.0).min(r.height() / 2.0).max(0.0);
    if radius <= 0.0 {
        return Some(PathBuilder::from_rect(r));
    }
    // Cubic circle approximation constant.
    let k = radius * 0.552_284_8;
    let (l, t, rt, b) = (r.left(), r.top(), r.right(), r.bottom());
    let mut p = PathBuilder::new();
    p.move_to(l + radius, t);
    p.line_to(rt - radius, t);
    p.cubic_to(rt - radius + k, t, rt, t + radius - k, rt, t + radius);
    p.line_to(rt, b - radius);
    p.cubic_to(rt, b - radius + k, rt - radius + k, b, rt - radius, b);
    p.line_to(l + radius, b);
    p.cubic_to(l + radius - k, b, l, b - radius + k, l, b - radius);
    p.line_to(l, t + radius);
    p.cubic_to(l, t + radius - k, l + radius - k, t, l + radius, t);
    p.close();
    p.finish()
}

/// Place `image` on its backdrop with padding, rounded corners and a shadow.
fn frame(image: Pixmap, beautify: &Beautify) -> Result<Pixmap, AnnotateError> {
    if beautify.backdrop == Backdrop::None {
        return Ok(image);
    }
    let radius = beautify.radius.min(32) as f32;
    let pad = beautify.effective_padding();
    let (w, h) = (image.width(), image.height());
    let (cw, ch) = (w + pad * 2, h + pad * 2);
    let mut out =
        Pixmap::new(cw, ch).ok_or_else(|| AnnotateError("could not allocate frame".into()))?;
    let full = Rect::from_xywh(0.0, 0.0, cw as f32, ch as f32)
        .ok_or_else(|| AnnotateError("empty frame".into()))?;
    match beautify.backdrop {
        Backdrop::None => {}
        Backdrop::Solid => {
            out.fill(Color::from_rgba8(SOLID[0], SOLID[1], SOLID[2], 255));
        }
        Backdrop::Gradient(index) => {
            let (from, to) = GRADIENTS[index % GRADIENTS.len()];
            let shader = LinearGradient::new(
                SkPoint::from_xy(0.0, 0.0),
                SkPoint::from_xy(cw as f32, ch as f32),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(from[0], from[1], from[2], 255)),
                    GradientStop::new(1.0, Color::from_rgba8(to[0], to[1], to[2], 255)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            )
            .unwrap_or(Shader::SolidColor(Color::from_rgba8(
                from[0], from[1], from[2], 255,
            )));
            let paint = Paint {
                shader,
                ..Paint::default()
            };
            out.fill_rect(full, &paint, Transform::identity(), None);
        }
    }
    let place = Rect::from_xywh(pad as f32, pad as f32, w as f32, h as f32)
        .ok_or_else(|| AnnotateError("empty image".into()))?;
    let shape = rounded_rect(place, radius)
        .ok_or_else(|| AnnotateError("could not build image outline".into()))?;
    if beautify.shadow && pad > 0 {
        draw_shadow(&mut out, &shape, pad);
    }
    let mut mask = Mask::new(cw, ch).ok_or_else(|| AnnotateError("mask".into()))?;
    mask.fill_path(&shape, FillRule::Winding, true, Transform::identity());
    out.draw_pixmap(
        pad as i32,
        pad as i32,
        image.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        Some(&mask),
    );
    Ok(out)
}

/// A soft drop shadow under `shape`: the shape's coverage, shifted down,
/// box-blurred three times (close to a Gaussian), at 35% black.
fn draw_shadow(out: &mut Pixmap, shape: &tiny_skia::Path, pad: u32) {
    let (w, h) = (out.width(), out.height());
    let Some(mut alpha) = Mask::new(w, h) else {
        return;
    };
    let offset = (pad as f32 / 6.0).round();
    alpha.fill_path(
        shape,
        FillRule::Winding,
        true,
        Transform::from_translate(0.0, offset),
    );
    let radius = (pad / 4).clamp(1, 32) as usize;
    let mut buf = alpha.data().to_vec();
    for _ in 0..3 {
        blur_pass(&mut buf, w as usize, h as usize, radius, true);
        blur_pass(&mut buf, w as usize, h as usize, radius, false);
    }
    let Some(mut shadow) = Pixmap::new(w, h) else {
        return;
    };
    for (px, a) in shadow
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(&buf)
    {
        px[3] = ((u16::from(*a) * 90) / 255) as u8;
    }
    out.draw_pixmap(
        0,
        0,
        shadow.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
}

/// One horizontal or vertical box blur pass with a running sum.
fn blur_pass(buf: &mut [u8], w: usize, h: usize, r: usize, horizontal: bool) {
    let (lines, len) = if horizontal { (h, w) } else { (w, h) };
    let index = |line: usize, i: usize| {
        if horizontal {
            line * w + i
        } else {
            i * w + line
        }
    };
    let window = (2 * r + 1) as u32;
    let mut row = vec![0u8; len];
    for line in 0..lines {
        for (i, v) in row.iter_mut().enumerate() {
            *v = buf[index(line, i)];
        }
        let at = |i: isize| -> u32 {
            if i < 0 || i as usize >= len {
                0
            } else {
                u32::from(row[i as usize])
            }
        };
        let mut sum: u32 = (-(r as isize)..=r as isize).map(at).sum();
        for i in 0..len {
            buf[index(line, i)] = (sum / window) as u8;
            sum += at(i as isize + r as isize + 1);
            sum -= at(i as isize - r as isize);
        }
    }
}

/// Where Save writes: `<stem>-edited.png` next to `original`. An image that
/// is already an `-edited` copy is saved over itself rather than chaining
/// `-edited-edited`.
pub fn edited_path(original: &Path) -> PathBuf {
    let stem = original
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "capture".into());
    let name = if stem.ends_with("-edited") {
        format!("{stem}.png")
    } else {
        format!("{stem}-edited.png")
    };
    original.with_file_name(name)
}

/// Encode `image` to `path` - JPEG when the extension says so, PNG otherwise -
/// through a temporary file, so a failed write never leaves a half image.
pub fn save_rendered(image: &Rendered, path: &Path) -> Result<(), AnnotateError> {
    let jpeg = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"));
    let rgba = image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())
        .ok_or_else(|| AnnotateError("bad rendered buffer".into()))?;
    let mut bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut bytes);
    let encoded = if jpeg {
        image::DynamicImage::ImageRgba8(rgba)
            .to_rgb8()
            .write_to(&mut cursor, image::ImageFormat::Jpeg)
    } else {
        rgba.write_to(&mut cursor, image::ImageFormat::Png)
    };
    encoded.map_err(|e| AnnotateError(format!("encode {}: {e}", path.display())))?;
    let temp = path.with_extension("part");
    write_atomic(&temp, path, &bytes)
        .map_err(|e| AnnotateError(format!("write {}: {e}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FONT: &[u8] = include_bytes!("../../desktop/assets/fonts/Inter-SemiBold.ttf");

    fn white(w: u32, h: u32) -> Vec<u8> {
        vec![255; (w * h * 4) as usize]
    }

    fn px(r: &Rendered, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * r.width + x) * 4) as usize;
        r.rgba[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn rect_stroke_lands_on_its_edge_only() {
        let shapes = [Annotation::Rect {
            a: Point::new(10.0, 10.0),
            b: Point::new(50.0, 50.0),
            color: [255, 0, 0],
            width: 4.0,
        }];
        let r = render(
            &white(64, 64),
            64,
            64,
            &shapes,
            &Beautify {
                radius: 0,
                ..Beautify::default()
            },
            &[],
        )
        .unwrap();
        assert_eq!((r.width, r.height), (64, 64));
        assert_eq!(px(&r, 10, 30), [255, 0, 0, 255]);
        assert_eq!(px(&r, 30, 30), [255, 255, 255, 255]);
    }

    #[test]
    fn pixelate_averages_each_block() {
        let mut img = white(24, 12);
        // Left half of the first block black: the block averages to grey.
        for y in 0..12 {
            for x in 0..6 {
                let i = (y * 24 + x) * 4;
                img[i..i + 3].copy_from_slice(&[0, 0, 0]);
            }
        }
        let shapes = [Annotation::Pixelate {
            a: Point::new(0.0, 0.0),
            b: Point::new(12.0, 12.0),
        }];
        let r = render(
            &img,
            24,
            12,
            &shapes,
            &Beautify {
                radius: 0,
                ..Beautify::default()
            },
            &[],
        )
        .unwrap();
        let grey = px(&r, 0, 0);
        assert_eq!(grey, px(&r, 11, 11));
        assert!((120..=135).contains(&grey[0]), "{grey:?}");
        assert_eq!(px(&r, 18, 6), [255, 255, 255, 255]);
    }

    #[test]
    fn highlighter_keeps_dark_pixels_dark() {
        let mut img = white(20, 20);
        img[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 3].copy_from_slice(&[0, 0, 0]);
        let shapes = [Annotation::Highlighter {
            points: vec![Point::new(0.0, 10.5), Point::new(20.0, 10.5)],
            color: [255, 220, 0],
            width: 8.0,
        }];
        let r = render(
            &img,
            20,
            20,
            &shapes,
            &Beautify {
                radius: 0,
                ..Beautify::default()
            },
            &[],
        )
        .unwrap();
        assert_eq!(px(&r, 10, 10), [0, 0, 0, 255]);
        assert_eq!(px(&r, 4, 10), [255, 220, 0, 255]);
    }

    #[test]
    fn beautify_pads_rounds_and_fills_backdrop() {
        let b = Beautify {
            backdrop: Backdrop::Solid,
            padding: 16,
            radius: 8,
            shadow: true,
            crop: None,
        };
        let r = render(&white(40, 30), 40, 30, &[], &b, &[]).unwrap();
        assert_eq!((r.width, r.height), (72, 62));
        assert_eq!(px(&r, 0, 0), [SOLID[0], SOLID[1], SOLID[2], 255]);
        assert_eq!(px(&r, 36, 31), [255, 255, 255, 255]);
        // The image's own corner is cut away by the radius.
        assert_ne!(px(&r, 16, 16), [255, 255, 255, 255]);
    }

    #[test]
    fn no_backdrop_exports_the_plain_image() {
        let r = render(&white(40, 30), 40, 30, &[], &Beautify::default(), &[]).unwrap();
        assert_eq!((r.width, r.height), (40, 30));
        assert_eq!(px(&r, 0, 0), [255, 255, 255, 255]);
    }

    #[test]
    fn edited_path_does_not_chain() {
        let p = Path::new("C:/x/shot 1.jpg");
        assert_eq!(edited_path(p), Path::new("C:/x/shot 1-edited.png"));
        assert_eq!(
            edited_path(&edited_path(p)),
            Path::new("C:/x/shot 1-edited.png")
        );
    }

    #[test]
    fn save_round_trips_png() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("a-edited.png");
        let image = Rendered {
            rgba: white(3, 2),
            width: 3,
            height: 2,
        };
        save_rendered(&image, &path).unwrap();
        let back = image::open(&path).unwrap().to_rgba8();
        assert_eq!(back.dimensions(), (3, 2));
        assert!(!path.with_extension("part").exists());
    }

    #[test]
    fn line_strokes_between_its_ends() {
        let shapes = [Annotation::Line {
            from: Point::new(5.0, 20.0),
            to: Point::new(35.0, 20.0),
            color: [255, 0, 0],
            width: 4.0,
        }];
        let r = render(&white(40, 40), 40, 40, &shapes, &Beautify::default(), &[]).unwrap();
        assert_eq!(px(&r, 20, 20), [255, 0, 0, 255]);
        // Round cap reaches past the end point.
        assert_eq!(px(&r, 4, 20), [255, 0, 0, 255]);
        assert_eq!(px(&r, 20, 10), [255, 255, 255, 255]);
    }

    #[test]
    fn step_fills_a_centred_circle_with_a_white_number() {
        let shapes = [Annotation::Step {
            at: Point::new(30.0, 30.0),
            n: 1,
            color: [0, 0, 255],
            size: 40.0,
        }];
        let r = render(&white(60, 60), 60, 60, &shapes, &Beautify::default(), FONT).unwrap();
        assert_eq!(px(&r, 30, 12), [0, 0, 255, 255]);
        assert_eq!(px(&r, 2, 2), [255, 255, 255, 255]);
        let whites = (16..44)
            .flat_map(|y| (16..44).map(move |x| (x, y)))
            .filter(|&(x, y)| px(&r, x, y) == [255, 255, 255, 255])
            .count();
        assert!(whites > 20, "number not drawn: {whites}");
    }

    #[test]
    fn spotlight_dims_only_outside() {
        let shapes = [Annotation::Spotlight {
            a: Point::new(10.0, 10.0),
            b: Point::new(30.0, 30.0),
        }];
        let r = render(&white(40, 40), 40, 40, &shapes, &Beautify::default(), &[]).unwrap();
        assert_eq!(px(&r, 20, 20), [255, 255, 255, 255]);
        let dim = px(&r, 2, 2);
        assert!((125..=129).contains(&dim[0]), "{dim:?}");
    }

    #[test]
    fn spotlight_never_dims_other_annotations() {
        let line = Annotation::Line {
            from: Point::new(2.0, 2.0),
            to: Point::new(8.0, 2.0),
            color: [255, 0, 0],
            width: 2.0,
        };
        let spot = Annotation::Spotlight {
            a: Point::new(20.0, 20.0),
            b: Point::new(30.0, 30.0),
        };
        let r = render(
            &white(40, 40),
            40,
            40,
            &[line, spot],
            &Beautify::default(),
            &[],
        )
        .unwrap();
        assert_eq!(px(&r, 5, 2), [255, 0, 0, 255]);
        let dim = px(&r, 35, 35);
        assert!((125..=129).contains(&dim[0]), "{dim:?}");
    }

    #[test]
    fn crop_keeps_annotations_in_source_pixels_and_clamps() {
        let shapes = [Annotation::Rect {
            a: Point::new(20.0, 20.0),
            b: Point::new(30.0, 30.0),
            color: [255, 0, 0],
            width: 2.0,
        }];
        let b = Beautify {
            crop: Some([Point::new(20.0, 20.0), Point::new(100.0, 35.0)]),
            ..Beautify::default()
        };
        let r = render(&white(40, 40), 40, 40, &shapes, &b, &[]).unwrap();
        assert_eq!((r.width, r.height), (20, 15));
        assert_eq!(px(&r, 0, 5), [255, 0, 0, 255]);
        let empty = Beautify {
            crop: Some([Point::new(5.0, 5.0), Point::new(5.0, 9.0)]),
            ..Beautify::default()
        };
        let r = render(&white(40, 40), 40, 40, &[], &empty, &[]).unwrap();
        assert_eq!((r.width, r.height), (40, 40));
    }

    #[test]
    fn serde_round_trips_the_contract() {
        let shapes = vec![
            Annotation::Line {
                from: Point::new(1.0, 2.0),
                to: Point::new(3.0, 4.0),
                color: [1, 2, 3],
                width: 4.0,
            },
            Annotation::Step {
                at: Point::new(5.0, 6.0),
                n: 2,
                color: [255, 0, 0],
                size: 28.0,
            },
            Annotation::Spotlight {
                a: Point::new(0.0, 0.0),
                b: Point::new(9.0, 9.0),
            },
        ];
        let json = serde_json::to_string(&shapes).unwrap();
        assert!(
            json.starts_with(r#"[{"kind":"line","from":{"x":1.0,"y":2.0}"#),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<Vec<Annotation>>(&json).unwrap(),
            shapes
        );
        let b = Beautify {
            backdrop: Backdrop::Gradient(2),
            crop: Some([Point::new(1.0, 1.0), Point::new(8.0, 8.0)]),
            ..Beautify::default()
        };
        let json = serde_json::to_string(&b).unwrap();
        assert!(
            json.contains(r#""backdrop":{"kind":"gradient","index":2}"#),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<Beautify>(&json).unwrap(), b);
        let old: Beautify = serde_json::from_str(r#"{"backdrop":{"kind":"solid"}}"#).unwrap();
        assert_eq!(old.crop, None);
        assert_eq!(old.backdrop, Backdrop::Solid);
    }
}
