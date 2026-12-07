//! The capture preview window.
//!
//! Opening a capture used to hand it to whatever app the system had for the
//! extension - Photos, a video player - which put the file in a window that
//! knows nothing about RapidCap: no Copy, no Delete to the Recycle Bin, and a
//! different app to close every time. This window shows the capture itself and
//! keeps the gallery's actions one click away, with the system app still on
//! the toolbar for anything it does better.
//!
//! There is one preview window, reused. Opening a second capture swaps the
//! content of the one already up and brings it to the front, so a run of
//! clicks through the gallery does not leave a stack of windows behind it.
//!
//! A video plays in place through [`crate::player`]: the full-size first frame
//! is up at once, and the decoded frames replace it as soon as they arrive.
//! Closing, Delete, Esc, or another capture drops the player, which stops
//! FFmpeg and the sound before anything else happens. GIFs animate: GPUI's
//! `img` decodes every frame and loops them, as long as the element has an id
//! to keep its frame counter in.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Global,
    KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels,
    Point, Render, RenderImage, Role, StyledImage as _, Task, Window, WindowBounds, WindowHandle,
    WindowOptions, actions, canvas, div, img, prelude::*, px, relative, size,
};

use rapidcap_capture::{SavedCapture, write_clipboard, write_clipboard_file};

use crate::controls::{action_button, icon_button};
use crate::gallery::{Kind, reveal_capture};
use crate::i18n::t;
use crate::icons::Icon;
use crate::platform::{drag_file_out, open_path};
use crate::player::{self, Player, Probe};
use crate::theme;
use crate::thumbs;
use crate::window::{custom_titlebar_options, window_titlebar};

actions!(
    rapidcap_preview,
    [
        ClosePreview,
        CopyPreview,
        RevealPreview,
        TogglePlay,
        TrimIn,
        TrimOut
    ]
);

/// How far a press travels before it becomes a file drag, in logical pixels.
const DRAG_OUT_THRESHOLD: f32 = 4.0;

/// Whether Esc copies the capture before closing: `screenshot.copy_on_esc`,
/// kept here by main so the preview needs no handle to the controller.
pub struct EscCopies(pub bool);

impl Global for EscCopies {}

/// The window's first and smallest size, in logical pixels: the Mac preview
/// window's numbers, so both apps open the same window.
const WIDTH: f32 = 760.0;
const HEIGHT: f32 = 520.0;
const MIN_WIDTH: f32 = 420.0;
const MIN_HEIGHT: f32 = 300.0;

/// The video bar floats over the bottom of the video like AVPlayerView's
/// inline controls: a small play button, a thin seek track, the time.
const PLAY: f32 = 22.0;
const PLAY_GLYPH: f32 = 11.0;
const SEEK_HEIGHT: f32 = 16.0;
const SEEK_TRACK: f32 = 3.0;
const SEEK_KNOB: f32 = 10.0;
/// Inset of the floating video bar from the video's edges.
const BAR_INSET: f32 = 8.0;
/// How often the UI asks the player for a due frame: twice per 60 Hz frame.
const TICK: Duration = Duration::from_millis(8);
/// The trim handles: as tall as the seek bar, thin enough to sit on it.
const TRIM_HANDLE_W: f32 = 4.0;
/// The handles' hit area, centred on the bar, so a 4px handle is easy to grab.
const TRIM_GRAB_W: f32 = 16.0;
/// The shortest cut the handles allow, so in and out never cross.
const TRIM_MIN: Duration = Duration::from_millis(100);

pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("escape", ClosePreview, Some("RapidCapPreview")),
        KeyBinding::new("secondary-c", CopyPreview, Some("RapidCapPreview")),
        KeyBinding::new("secondary-s", RevealPreview, Some("RapidCapPreview")),
        KeyBinding::new("space", TogglePlay, Some("RapidCapPreview")),
        KeyBinding::new("i", TrimIn, Some("RapidCapPreview")),
        KeyBinding::new("o", TrimOut, Some("RapidCapPreview")),
    ]
}

/// What the gallery needs to hear from the preview.
pub enum PreviewEvent {
    /// The capture is in the Recycle Bin and the window is closing.
    Deleted(PathBuf),
}

/// The one preview window, if it has been opened. A handle to a window that
/// has since closed is not cleared: updating it fails, and that is the signal
/// to open a fresh one.
#[derive(Default)]
struct Slot(Option<WindowHandle<PreviewView>>);

impl Global for Slot {}

/// The file the preview shows, if it is open.
pub fn showing(cx: &mut App) -> Option<PathBuf> {
    let handle = cx.try_global::<Slot>().and_then(|slot| slot.0)?;
    handle.read(cx).ok().map(|view| view.path.clone())
}

/// Close the preview while it still shows exactly `shown`.
pub fn close_if_showing(shown: &Path, cx: &mut App) {
    if let Some(handle) = cx.try_global::<Slot>().and_then(|slot| slot.0) {
        let _ = handle.update(cx, |view, window, _cx| {
            if view.path == shown {
                view.stop_video(window);
                window.remove_window();
            }
        });
    }
}

/// Show `path` in the preview window, opening it if none is up.
pub fn open_preview(
    cx: &mut App,
    path: &Path,
    thumb_dir: &Path,
) -> anyhow::Result<Entity<PreviewView>> {
    if let Some(handle) = cx.try_global::<Slot>().and_then(|slot| slot.0)
        && let Ok(view) = handle.update(cx, |view, window, cx| {
            view.show(path, window, cx);
            window.activate_window();
            cx.entity()
        })
    {
        return Ok(view);
    }
    let bounds = Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx);
    let path = path.to_path_buf();
    let thumb_dir = thumb_dir.to_path_buf();
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
            focus: true,
            show: true,
            app_id: Some("com.inspire.rapidcap.preview".into()),
            titlebar: Some(custom_titlebar_options("RapidCap")),
            ..Default::default()
        },
        |window, cx| {
            cx.new(|cx| {
                let mut view = PreviewView {
                    path: PathBuf::new(),
                    kind: None,
                    thumb: None,
                    thumb_dir,
                    generation: 0,
                    video: None,
                    area: Rc::default(),
                    bar: Rc::default(),
                    _ticker: None,
                    focus_handle: cx.focus_handle(),
                    trim: None,
                    shown_at: Instant::now(),
                    trim_state: TrimState::Idle,
                    copy_error: None,
                    press: None,
                };
                view.show(&path, window, cx);
                view
            })
        },
    )?;
    cx.set_global(Slot(Some(handle)));
    handle.update(cx, |_, _, cx| cx.entity())
}

pub struct PreviewView {
    path: PathBuf,
    kind: Option<Kind>,
    /// A video's full-size first frame, once FFmpeg has written it.
    thumb: Option<PathBuf>,
    thumb_dir: PathBuf,
    /// Bumped by every [`Self::show`], so a thumbnail for a video that has
    /// since been replaced in the window does not land on the new one.
    generation: u64,
    /// The playing video, once FFmpeg has described it.
    video: Option<Video>,
    /// The video area and the seek bar as last laid out, for the decode size
    /// and for turning a click into a time.
    area: Rc<Cell<Bounds<Pixels>>>,
    bar: Rc<Cell<Bounds<Pixels>>>,
    _ticker: Option<Task<()>>,
    focus_handle: FocusHandle,
    /// The in and out points of a video or GIF, once its length is known.
    trim: Option<Trim>,
    /// When the capture went up: where a looping GIF is, for I and O.
    shown_at: Instant,
    trim_state: TrimState,
    /// Why the last copy failed, shown under the capture until the next one.
    copy_error: Option<String>,
    /// Where a press on the capture went down, until it moves far enough to
    /// become a file drag or is released.
    press: Option<Point<Pixels>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrimState {
    Idle,
    Saving,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    In,
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Trim {
    duration: Duration,
    start: Duration,
    end: Duration,
    drag: Option<Edge>,
}

impl Trim {
    fn new(duration: Duration) -> Self {
        Self {
            duration,
            start: Duration::ZERO,
            end: duration,
            drag: None,
        }
    }

    fn is_whole(&self) -> bool {
        self.start.is_zero() && self.end >= self.duration
    }

    /// Move one edge to `at`, kept inside the clip and `TRIM_MIN` from the other.
    fn set(&mut self, edge: Edge, at: Duration) {
        let at = at.min(self.duration);
        match edge {
            Edge::In => self.start = at.min(self.end.saturating_sub(TRIM_MIN)),
            Edge::Out => self.end = at.max(self.start + TRIM_MIN).min(self.duration),
        }
    }

    fn fraction(&self, at: Duration) -> f32 {
        if self.duration.is_zero() {
            0.0
        } else {
            (at.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0)
        }
    }

    /// `at` pulled into the kept range, for seeks and playback.
    fn clamp(&self, at: Duration) -> Duration {
        at.clamp(self.start, self.end)
    }
}

struct Video {
    probe: Probe,
    player: Option<Player>,
    /// The decoded frame on screen; the poster shows until the first one.
    frame: Option<Arc<RenderImage>>,
    /// The frame before it, kept in the atlas until the next swap.
    retired: Option<Arc<RenderImage>>,
    position: Duration,
    playing: bool,
    /// Where the seek bar is being dragged to.
    scrub: Option<Duration>,
}

impl EventEmitter<PreviewEvent> for PreviewView {}

impl PreviewView {
    fn show(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_video(window);
        self.path = path.to_path_buf();
        self.kind = Kind::of(path);
        self.thumb = None;
        self.trim = None;
        self.trim_state = TrimState::Idle;
        self.copy_error = None;
        self.press = None;
        self.shown_at = Instant::now();
        self.generation = self.generation.wrapping_add(1);
        window.set_window_title(&file_name(path));
        self.focus_handle.focus(window, cx);
        cx.notify();
        if self.kind == Some(Kind::Gif) {
            self.probe_gif_length(window, cx);
        }
        if self.kind != Some(Kind::Mp4) {
            return;
        }
        // Not the gallery's thumbnail: that is a 144px crop and turns to mush
        // stretched over the window. A re-open of the same file is one stat.
        let generation = self.generation;
        let source = self.path.clone();
        let dir = self.thumb_dir.clone();
        cx.spawn(async move |this, cx| {
            let thumb = cx
                .background_spawn(async move {
                    let modified = std::fs::metadata(&source).ok()?.modified().ok()?;
                    thumbs::poster(&source, modified, &dir)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.thumb = thumb;
                    cx.notify();
                }
            });
        })
        .detach();

        let source = self.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let probe = cx
                .background_spawn(async move { player::probe(&source) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(probe) = probe.filter(|_| this.generation == generation) else {
                    return;
                };
                this.trim = (!probe.duration.is_zero()).then(|| Trim::new(probe.duration));
                this.video = Some(Video {
                    probe,
                    player: None,
                    frame: None,
                    retired: None,
                    position: Duration::ZERO,
                    playing: true,
                    scrub: None,
                });
                this.start_player(Duration::ZERO, window, cx);
                this._ticker = Some(cx.spawn_in(window, async move |this, cx| {
                    loop {
                        cx.background_executor().timer(TICK).await;
                        if this
                            .update_in(cx, |this, window, cx| this.tick(window, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
            });
        })
        .detach();
    }

    /// Drop the player and its frame: FFmpeg and the sound stop here, and the
    /// file is no longer open when this returns.
    fn stop_video(&mut self, window: &mut Window) {
        self._ticker = None;
        if let Some(mut video) = self.video.take() {
            video.player = None;
            for frame in [video.frame.take(), video.retired.take()]
                .into_iter()
                .flatten()
            {
                let _ = window.drop_image(frame);
            }
        }
    }

    /// Decode from `at`, at the size the video area has on screen.
    ///
    /// Spawned right here on the UI thread: it is two process spawns, no
    /// decoding, and a start that finished later on another thread could
    /// open the file after Delete or Esc had already stopped the player.
    fn start_player(&mut self, at: Duration, window: &mut Window, cx: &mut Context<Self>) {
        let Some(video) = &mut self.video else { return };
        video.player = None;
        video.position = at;
        let area = self.area.get().size;
        let area = if area.width > px(0.0) {
            area
        } else {
            window.viewport_size()
        };
        let scale = window.scale_factor();
        let view = (
            (area.width.as_f32() * scale) as u32,
            (area.height.as_f32() * scale) as u32,
        );
        let probe = video.probe;
        let decode = player::fit((probe.width, probe.height), view);
        match Player::start(&self.path, &probe, at, decode) {
            Ok(started) => video.player = Some(started),
            Err(error) => tracing::error!(%error, "preview player"),
        }
        cx.notify();
    }

    /// Hand the due frame to the screen. A paused player only exists to show
    /// the frame at a seek, so it goes as soon as that frame is up.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(video) = &mut self.video else { return };
        let Some(player) = &mut video.player else {
            return;
        };
        let tick = player.tick(Instant::now());
        let shown = tick.frame.is_some();
        if let Some(frame) = tick.frame
            && let Some(old) = video.frame.replace(frame)
            // The last drawn scene still samples `old`'s atlas tile until the
            // next draw, so its texture goes one swap later.
            && let Some(stale) = video.retired.replace(old)
        {
            let _ = window.drop_image(stale);
        }
        if video.playing && shown {
            video.position = tick.position.min(video.probe.duration);
        }
        // A cut clip loops inside its range, as Cap does: past the out point
        // (or at the file's end) playback starts again from the in point.
        let cut = self.trim.filter(|trim| !trim.is_whole());
        if let Some(trim) = cut
            && video.playing
            && (tick.ended || video.position >= trim.end)
        {
            video.position = trim.start;
            self.start_player(trim.start, window, cx);
            return;
        }
        if tick.ended {
            video.player = None;
            if video.playing {
                video.playing = false;
                video.position = video.probe.duration;
            }
            cx.notify();
        } else if !video.playing && shown {
            video.player = None;
        }
        if shown {
            cx.notify();
        }
    }

    fn toggle_play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(video) = &mut self.video else { return };
        video.playing = !video.playing;
        if video.playing {
            // From the top again once a clip has played out; a cut clip
            // always plays from inside its range.
            let at = if video.position >= video.probe.duration {
                Duration::ZERO
            } else {
                video.position
            };
            let at = match self.trim.filter(|trim| !trim.is_whole()) {
                Some(trim) if at < trim.start || at >= trim.end => trim.start,
                _ => at,
            };
            self.start_player(at, window, cx);
        } else {
            video.player = None;
        }
        cx.notify();
    }

    /// Where `x` on the bar seeks to, clamped into the trim range.
    fn seek_at(&self, x: Pixels) -> Option<Duration> {
        let video = self.video.as_ref()?;
        let bar = self.bar.get();
        let at = player::seek_target(
            x.as_f32(),
            bar.origin.x.as_f32(),
            bar.size.width.as_f32(),
            video.probe.duration,
        );
        Some(self.trim.map_or(at, |trim| trim.clamp(at)))
    }

    /// After an edge moves: a playhead left outside the cut jumps to the in
    /// point, restarting the player there if it was playing.
    fn keep_in_trim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(trim) = self.trim else { return };
        let Some(video) = &mut self.video else { return };
        if video.position >= trim.start && video.position < trim.end {
            return;
        }
        video.position = trim.start;
        if video.playing {
            self.start_player(trim.start, window, cx);
        }
        cx.notify();
    }

    /// The handle within half a grab width of `x`, nearest first. Checked by
    /// the seek bar itself too, so a press at either end of the track grabs
    /// the handle instead of seeking.
    fn handle_at(&self, x: Pixels) -> Option<Edge> {
        let trim = self.trim?;
        let bar = self.bar.get();
        let x = x.as_f32();
        let left = bar.origin.x.as_f32();
        let width = bar.size.width.as_f32();
        let reach = theme::u(TRIM_GRAB_W / 2.0).as_f32();
        [(Edge::Out, trim.end), (Edge::In, trim.start)]
            .into_iter()
            .map(|(edge, at)| (edge, (left + width * trim.fraction(at) - x).abs()))
            .filter(|&(_, gap)| gap <= reach)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(edge, _)| edge)
    }

    fn scrub(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let target = self.seek_at(x);
        if let Some(video) = &mut self.video {
            video.scrub = target;
            cx.notify();
        }
    }

    /// Seek on release, not on every move: each seek is a new FFmpeg run.
    fn finish_scrub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.video.as_mut().and_then(|video| video.scrub.take()) else {
            return;
        };
        self.start_player(at, window, cx);
        cx.notify();
    }

    fn open_external(&self) {
        if let Err(error) = open_path(&self.path) {
            tracing::error!(%error, path = %self.path.display(), "open capture");
        }
    }

    /// Recycle Bin, then close. A failed delete leaves the window up on the
    /// file that is still there, which is the only honest answer.
    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // FFmpeg holds the file open, and Windows will not recycle it then.
        self.stop_video(window);
        // The trash closes this window itself once the file is gone (it is
        // the preview of that file); here only the gallery is told.
        let path = self.path.clone();
        let task = crate::trash::trash_capture(&path, cx);
        cx.spawn(async move |this, cx| match task.await {
            Ok(()) => {
                let _ = this.update(cx, |_, cx| cx.emit(PreviewEvent::Deleted(path)));
            }
            Err(error) => tracing::error!(%error, path = %path.display(), "delete capture"),
        })
        .detach();
    }

    /// Esc first puts a moved trim back; on an untouched one it closes.
    fn close(&mut self, _: &ClosePreview, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(trim) = self.trim.as_mut().filter(|trim| !trim.is_whole()) {
            *trim = Trim::new(trim.duration);
            self.trim_state = TrimState::Idle;
            cx.notify();
            return;
        }
        // Esc copies first, so a shot is one Esc away from a paste. A copy
        // that fails keeps the window up with the reason under the capture.
        let copies = cx.try_global::<EscCopies>().is_none_or(|copies| copies.0);
        if copies && !self.copy(cx) {
            return;
        }
        self.stop_video(window);
        window.remove_window();
    }

    /// The file on the clipboard; on failure the reason goes on screen.
    fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        // A still goes on as pixels plus the file, so Paint and chat apps
        // paste the picture; video and GIF go as the file alone.
        let written = if matches!(self.kind, Some(Kind::Png | Kind::Jpg)) {
            copy_image(&self.path)
        } else {
            write_clipboard_file(&self.path).map_err(|error| error.to_string())
        };
        match written {
            Ok(()) => {
                self.copy_error = None;
                cx.notify();
                true
            }
            Err(error) => {
                tracing::error!(%error, path = %self.path.display(), "copy capture");
                self.copy_error =
                    Some(t("Copy failed: {error}").replace("{error}", &error.to_string()));
                cx.notify();
                false
            }
        }
    }

    /// A press on the capture that travelled far enough becomes a file drag
    /// of the saved file. The window stays up whatever the drop does.
    fn drag_out(&mut self, at: Point<Pixels>) {
        let Some(from) = self.press else { return };
        let busy = self.trim.is_some_and(|trim| trim.drag.is_some())
            || self
                .video
                .as_ref()
                .is_some_and(|video| video.scrub.is_some());
        if busy {
            self.press = None;
            return;
        }
        let travel = at - from;
        if travel.x.abs().max(travel.y.abs()) < px(DRAG_OUT_THRESHOLD) {
            return;
        }
        // The OLE drag loop owns the mouse from here: no release comes back.
        self.press = None;
        drag_file_out(&self.path);
    }

    /// A GIF has no player to read its length from, so ask FFmpeg for it.
    fn probe_gif_length(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.generation;
        let source = self.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let probe = cx
                .background_spawn(async move { player::probe(&source) })
                .await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.generation != generation {
                    return;
                }
                this.trim = probe
                    .filter(|probe| !probe.duration.is_zero())
                    .map(|probe| Trim::new(probe.duration));
                cx.notify();
            });
        })
        .detach();
    }

    /// Where I and O put a handle: the video's position, or for a GIF, how far
    /// its loop has run since it went up.
    fn playhead(&self) -> Option<Duration> {
        if let Some(video) = &self.video {
            return Some(video.scrub.unwrap_or(video.position));
        }
        let trim = self.trim?;
        let elapsed = self.shown_at.elapsed().as_secs_f64();
        Some(Duration::from_secs_f64(
            elapsed % trim.duration.as_secs_f64(),
        ))
    }

    fn trim_at_playhead(&mut self, edge: Edge, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.playhead() else { return };
        if let Some(trim) = self.trim.as_mut() {
            trim.set(edge, at);
            self.trim_state = TrimState::Idle;
            self.keep_in_trim(window, cx);
            cx.notify();
        }
    }

    fn drag_trim(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let bar = self.bar.get();
        let Some(trim) = self.trim.as_mut() else {
            return;
        };
        let Some(edge) = trim.drag else { return };
        let at = player::seek_target(
            x.as_f32(),
            bar.origin.x.as_f32(),
            bar.size.width.as_f32(),
            trim.duration,
        );
        trim.set(edge, at);
        self.trim_state = TrimState::Idle;
        cx.notify();
    }

    /// Cut the trim into a new file beside the capture, then show that file.
    fn save_trimmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(trim) = self.trim.filter(|trim| !trim.is_whole()) else {
            return;
        };
        if self.trim_state == TrimState::Saving {
            return;
        }
        self.trim_state = TrimState::Saving;
        cx.notify();
        let generation = self.generation;
        let source = self.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    rapidcap_capture::save_trimmed(&source, trim.start, trim.end)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match saved {
                Ok(path) if this.generation == generation => this.show(&path, window, cx),
                Ok(_) => {}
                Err(error) => {
                    tracing::error!(%error, "save trimmed");
                    if this.generation == generation {
                        this.trim_state = TrimState::Failed;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// The in and out handles, for whichever bar the clip has: a thin accent
    /// bar centred in a wider hit area.
    fn trim_handles(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(trim) = self.trim else {
            return Vec::new();
        };
        [(Edge::In, trim.start), (Edge::Out, trim.end)]
            .into_iter()
            .map(|(edge, at)| {
                div()
                    .absolute()
                    .top_0()
                    .left(relative(trim.fraction(at)))
                    .ml(theme::u(-TRIM_GRAB_W / 2.0))
                    .w(theme::u(TRIM_GRAB_W))
                    .h(theme::u(SEEK_HEIGHT))
                    .flex()
                    .justify_center()
                    .cursor_ew_resize()
                    .child(
                        div()
                            .w(theme::u(TRIM_HANDLE_W))
                            .h_full()
                            .rounded(theme::u(theme::RADIUS_PILL))
                            .bg(theme::accent()),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            let edge = this.handle_at(event.position.x).unwrap_or(edge);
                            if let Some(trim) = this.trim.as_mut() {
                                trim.drag = Some(edge);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// `Trim 00:02.1 – 00:14.8`, a GIF's own track, and Save trimmed.
    fn trim_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let trim = self.trim?;
        let label = t("Trim {in} – {out}")
            .replace("{in}", &player::trim_clock(trim.start))
            .replace("{out}", &player::trim_clock(trim.end));
        let bar = self.bar.clone();
        let gif_track = (self.video.is_none()).then(|| {
            div()
                .flex_1()
                .h(theme::u(SEEK_HEIGHT))
                .relative()
                .child(
                    canvas(move |bounds, _, _| bar.set(bounds), |_, _, _, _| {})
                        .absolute()
                        .size_full(),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(theme::u((SEEK_HEIGHT - SEEK_TRACK) / 2.0))
                        .h(theme::u(SEEK_TRACK))
                        .rounded(theme::u(theme::RADIUS_PILL))
                        .bg(theme::bg_track()),
                )
                .children(self.trim_handles(cx))
        });
        let action: AnyElement = match self.trim_state {
            TrimState::Saving => div()
                .text_size(theme::u(theme::TEXT_SECONDARY))
                .text_color(theme::text_muted())
                .child(t("Saving…"))
                .into_any_element(),
            _ if trim.is_whole() => div().into_any_element(),
            _ => action_button("preview-save-trimmed", t("Save trimmed"), false)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.save_trimmed(window, cx);
                }))
                .into_any_element(),
        };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::u(theme::SPACE_8))
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::u(theme::TEXT_SECONDARY))
                        .text_color(if self.trim_state == TrimState::Failed {
                            theme::danger()
                        } else {
                            theme::text_secondary()
                        })
                        .child(if self.trim_state == TrimState::Failed {
                            t("Trim failed").to_string()
                        } else {
                            label
                        }),
                )
                .child(gif_track.unwrap_or_else(|| div().flex_1()))
                .child(action)
                .into_any_element(),
        )
    }

    /// Hand an image to the editor window (`editor.rs`).
    pub fn edit_image(path: &Path, cx: &mut App) {
        if let Err(error) = crate::editor::open_editor(path, cx) {
            tracing::error!(%error, path = %path.display(), "edit capture");
        }
    }

    fn content(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.kind != Some(Kind::Mp4) {
            // The id is what lets a GIF animate: GPUI keeps the frame counter
            // in element state, and an element without an id has none.
            return img(self.path.clone())
                .size_full()
                .object_fit(ObjectFit::Contain)
                // A file the decoder cannot read says so, as the Mac does.
                .with_fallback(|| {
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(theme::u(theme::TEXT_SECONDARY))
                        .text_color(theme::text_secondary())
                        .child(t("This file cannot be shown"))
                        .into_any_element()
                })
                .id("rapidcap-preview-image")
                .into_any_element();
        }
        let area = self.area.clone();
        let picture = match self.video.as_ref().and_then(|video| video.frame.clone()) {
            Some(frame) => Some(img(frame)),
            None => self.thumb.clone().map(img),
        };
        div()
            .size_full()
            .relative()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(
                        canvas(move |bounds, _, _| area.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .children(picture.map(|picture| {
                        picture
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(ObjectFit::Contain)
                    })),
            )
            .children(self.video.as_ref().map(|video| {
                div()
                    .absolute()
                    .left(theme::u(BAR_INSET))
                    .right(theme::u(BAR_INSET))
                    .bottom(theme::u(BAR_INSET))
                    .child(self.controls(video, cx))
            }))
            .into_any_element()
    }
}

impl PreviewView {
    fn controls(&self, video: &Video, cx: &mut Context<Self>) -> AnyElement {
        let duration = video.probe.duration;
        let position = video.scrub.unwrap_or(video.position).min(duration);
        let fraction = if duration.is_zero() {
            0.0
        } else {
            position.as_secs_f32() / duration.as_secs_f32()
        };
        let (icon, label) = if video.playing {
            (Icon::Pause, t("Pause"))
        } else {
            (Icon::Play, t("Play"))
        };
        let bar = self.bar.clone();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::u(8.0))
            .px(theme::u(6.0))
            .py(theme::u(4.0))
            .rounded(theme::u(theme::RADIUS_PILL))
            .bg(theme::hud_glass())
            .child(
                div()
                    .id("preview-play")
                    .accessibility_id("rapidcap.preview.play")
                    .role(Role::Button)
                    .aria_label(label)
                    .size(theme::u(PLAY))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(theme::u(theme::RADIUS_PILL))
                    .bg(theme::thumb_action())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::thumb_action_hover()))
                    .child(icon.element(theme::u(PLAY_GLYPH), theme::text_primary()))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.toggle_play(window, cx);
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(theme::u(theme::TEXT_SECONDARY))
                    .text_color(theme::text_muted())
                    .child(player::time_label(position, duration)),
            )
            .child(
                div()
                    .id("preview-seek")
                    .accessibility_id("rapidcap.preview.seek")
                    .role(Role::Slider)
                    .aria_label(t("Playback position"))
                    .aria_numeric_value(position.as_secs_f64())
                    .flex_1()
                    .h(theme::u(SEEK_HEIGHT))
                    .relative()
                    .cursor_pointer()
                    .child(
                        canvas(move |bounds, _, _| bar.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .top(theme::u((SEEK_HEIGHT - SEEK_TRACK) / 2.0))
                            .h(theme::u(SEEK_TRACK))
                            .rounded(theme::u(theme::RADIUS_PILL))
                            .bg(theme::bg_track())
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fraction))
                                    .rounded(theme::u(theme::RADIUS_PILL))
                                    .bg(theme::accent()),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(theme::u((SEEK_HEIGHT - SEEK_KNOB) / 2.0))
                            .left(relative(fraction))
                            .ml(theme::u(-SEEK_KNOB / 2.0))
                            .size(theme::u(SEEK_KNOB))
                            .rounded(theme::u(theme::RADIUS_PILL))
                            .bg(theme::text_primary()),
                    )
                    .children(self.trim_handles(cx))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            if let Some(edge) = this.handle_at(event.position.x)
                                && let Some(trim) = this.trim.as_mut()
                            {
                                trim.drag = Some(edge);
                                return;
                            }
                            this.scrub(event.position.x, cx);
                        }),
                    ),
            )
            .into_any_element()
    }
}

impl Render for PreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        // Decoded images live as long as this window, not the process.
        theme::ui_text(div())
            .image_cache(gpui::retain_all("preview-images"))
            .key_context("RapidCapPreview")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(|this, _: &CopyPreview, _, cx| {
                this.copy(cx);
            }))
            .on_action(cx.listener(|this, _: &RevealPreview, _, _| {
                reveal_capture(&this.path);
            }))
            .on_action(cx.listener(|this, _: &TogglePlay, window, cx| {
                this.toggle_play(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TrimIn, window, cx| {
                this.trim_at_playhead(Edge::In, window, cx);
            }))
            .on_action(cx.listener(|this, _: &TrimOut, window, cx| {
                this.trim_at_playhead(Edge::Out, window, cx);
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if this.press.is_some() {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.drag_out(event.position);
                    } else {
                        this.press = None;
                    }
                }
                if this.trim.is_some_and(|trim| trim.drag.is_some()) {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.drag_trim(event.position.x, cx);
                    } else if let Some(trim) = this.trim.as_mut() {
                        trim.drag = None;
                        this.keep_in_trim(window, cx);
                    }
                    return;
                }
                if this
                    .video
                    .as_ref()
                    .is_some_and(|video| video.scrub.is_some())
                {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.scrub(event.position.x, cx);
                    } else {
                        this.finish_scrub(window, cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, window, cx| {
                    this.press = None;
                    if let Some(trim) = this.trim.as_mut()
                        && trim.drag.take().is_some()
                    {
                        this.keep_in_trim(window, cx);
                    }
                    this.finish_scrub(window, cx);
                }),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_body())
            .text_color(theme::text_primary())
            .child(window_titlebar(file_name(&self.path)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .p(theme::u(theme::SPACE_12))
                    .gap(theme::u(theme::SPACE_8))
                    .child(
                        div().flex_1().min_h_0().child(
                            div()
                                .size_full()
                                .rounded(theme::u(theme::RADIUS))
                                .overflow_hidden()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, _, _| {
                                        this.press = Some(event.position);
                                    }),
                                )
                                .child(self.content(cx)),
                        ),
                    )
                    .children(self.copy_error.clone().map(|error| {
                        div()
                            .id("preview-copy-error")
                            .flex_none()
                            .text_size(theme::u(theme::TEXT_SECONDARY))
                            .text_color(theme::danger())
                            .child(error)
                    }))
                    .children(self.trim_row(cx))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(theme::u(theme::SPACE_8))
                            .child(icon_button("preview-copy", Icon::Copy, t("Copy"), {
                                let view = view.clone();
                                move |_, _, cx| {
                                    if let Some(view) = view.upgrade() {
                                        view.update(cx, |this, cx| {
                                            this.copy(cx);
                                        });
                                    }
                                }
                            }))
                            .child(icon_button(
                                "preview-reveal",
                                Icon::Folder,
                                t("Show in folder"),
                                {
                                    let view = view.clone();
                                    move |_, _, cx| {
                                        if let Some(view) = view.upgrade() {
                                            reveal_capture(&view.read(cx).path);
                                        }
                                    }
                                },
                            ))
                            .child(icon_button("preview-delete", Icon::Delete, t("Delete"), {
                                let view = view.clone();
                                move |_, window, cx| {
                                    if let Some(view) = view.upgrade() {
                                        view.update(cx, |this, cx| this.delete(window, cx));
                                    }
                                }
                            }))
                            .when(matches!(self.kind, Some(Kind::Png | Kind::Jpg)), |row| {
                                let view = view.clone();
                                row.child(icon_button(
                                    "preview-edit",
                                    Icon::Pencil,
                                    t("Edit"),
                                    move |_, _, cx| {
                                        if let Some(view) = view.upgrade() {
                                            let path = view.read(cx).path.clone();
                                            PreviewView::edit_image(&path, cx);
                                        }
                                    },
                                ))
                            })
                            .children(extract_buttons(&view, self.kind))
                            .child(div().flex_1().min_w(theme::u(6.0)))
                            .child(icon_button(
                                "preview-open",
                                Icon::Open,
                                t("Open with default app"),
                                move |_, _, cx| {
                                    if let Some(view) = view.upgrade() {
                                        view.read(cx).open_external();
                                    }
                                },
                            )),
                    ),
            )
    }
}

/// The image's pixels and its file on the clipboard together.
fn copy_image(path: &Path) -> Result<(), String> {
    let rgba = image::open(path)
        .map_err(|error| error.to_string())?
        .into_rgba8();
    let (width, height) = rgba.dimensions();
    write_clipboard(&SavedCapture {
        path: path.to_path_buf(),
        rgba: rgba.into_raw(),
        width,
        height,
    })
    .map_err(|error| error.to_string())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Copy text and Pin, for stills. Windows only: the GPUI macOS build has no
/// OCR backend or pin window (the Mac app does both natively).
#[cfg(windows)]
fn extract_buttons(view: &gpui::WeakEntity<PreviewView>, kind: Option<Kind>) -> Option<gpui::Div> {
    if !matches!(kind, Some(Kind::Png | Kind::Jpg)) {
        return None;
    }
    let text_view = view.clone();
    let pin_view = view.clone();
    Some(
        div()
            .flex()
            .items_center()
            .gap(theme::u(theme::SPACE_8))
            .child(
                action_button("preview-copy-text", t("Copy text"), false).on_click(
                    move |_, _, cx| {
                        let Some(view) = text_view.upgrade() else {
                            return;
                        };
                        let path = view.read(cx).path.clone();
                        let since = rapidcap_capture::clipboard_sequence();
                        let task = cx.background_executor().spawn(async move {
                            crate::extract::copy_text_from_file(&path, since)
                        });
                        let weak = view.downgrade();
                        cx.spawn(async move |cx| {
                            let result = task.await;
                            cx.update(|cx| match result {
                                Ok(copied) => crate::extract::announce(cx, &copied),
                                Err(error) => {
                                    tracing::error!(%error, "copy text from preview");
                                    let _ = weak.update(cx, |this, cx| {
                                        this.copy_error = Some(
                                            t("Copy text failed: {error}")
                                                .replace("{error}", &error),
                                        );
                                        cx.notify();
                                    });
                                }
                            });
                        })
                        .detach();
                    },
                ),
            )
            .child(
                action_button("preview-pin", t("Pin"), false).on_click(move |_, _, cx| {
                    if let Some(view) = pin_view.upgrade() {
                        let path = view.read(cx).path.clone();
                        if let Err(error) = crate::pin::pin_file(cx, &path) {
                            tracing::error!(%error, "pin from preview");
                        }
                    }
                }),
            ),
    )
}

#[cfg(not(windows))]
fn extract_buttons(
    _view: &gpui::WeakEntity<PreviewView>,
    _kind: Option<Kind>,
) -> Option<gpui::Div> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    #[test]
    fn trim_edges_stay_in_the_clip_and_apart() {
        let mut trim = Trim::new(Duration::from_secs(10));
        assert!(trim.is_whole());
        trim.set(Edge::Out, Duration::from_secs(20));
        assert_eq!(trim.end, Duration::from_secs(10), "clamped to the clip");
        trim.set(Edge::Out, Duration::from_secs(4));
        trim.set(Edge::In, Duration::from_secs(9));
        assert_eq!(
            trim.start,
            Duration::from_secs(4) - TRIM_MIN,
            "in stays before out"
        );
        trim.set(Edge::Out, Duration::ZERO);
        assert_eq!(trim.end, trim.start + TRIM_MIN, "out stays after in");
        assert!(!trim.is_whole());
    }

    #[gpui::test]
    fn one_preview_is_reused_and_escape_closes_it(cx: &mut TestAppContext) {
        cx.update(|cx| cx.bind_keys(key_bindings()));
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a.png");
        let second = dir.path().join("b.png");
        std::fs::write(&first, b"").unwrap();
        std::fs::write(&second, b"").unwrap();
        let thumbs = dir.path().join("thumbs");
        // The files are not images; Esc copying is covered by hand.
        cx.update(|cx| cx.set_global(EscCopies(false)));

        let a = cx.update(|cx| open_preview(cx, &first, &thumbs)).unwrap();
        let b = cx.update(|cx| open_preview(cx, &second, &thumbs)).unwrap();
        cx.run_until_parked();
        assert_eq!(a.entity_id(), b.entity_id(), "same view, not a second one");
        assert_eq!(cx.windows().len(), 1, "one window");
        assert_eq!(b.read_with(cx, |view, _| view.path.clone()), second);

        let window = cx.windows()[0];
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(cx.windows().is_empty(), "escape closed the preview");

        // A closed preview is not reused: the next open makes a new window.
        cx.update(|cx| open_preview(cx, &first, &thumbs)).unwrap();
        assert_eq!(cx.windows().len(), 1);
    }
}
