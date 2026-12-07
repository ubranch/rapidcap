//! Recent captures.
//!
//! A view of a folder, not a database. It reads `AppPaths::capture_root`,
//! sorts by modified time and draws the first [`RECENT`] entries whose
//! extension it recognises. Nothing is indexed, nothing needs migrating, and a
//! file dropped into that folder by hand shows up like any other - which is
//! what a capture tool should do.
//!
//! Thumbnails arrive after the listing does, not with it: a first look at a
//! folder of sixty captures has to decode sixty images and run `ffmpeg` over
//! every clip, and the grid is drawn and scrollable throughout. Until each one
//! lands its tile paints the placeholder tone the design specifies, which is
//! also what a tile whose file cannot be read keeps forever - see [`crate::thumbs`].
//!
//! Delete goes to the Recycle Bin, behind one inline "Delete?" on the tile: a
//! single stray click on a hover button should not cost a capture, and an
//! inline Yes/No is one more click, not a modal in front of the grid. Ctrl and
//! Shift click build a selection; the Delete key asks once for all of it.
//!
//! Copy, Show in folder and Delete appear on hover. The tile itself is a tab
//! stop and opens the file, and the Delete key asks about the focused one.
//! The search box above the grid filters by file name as you type; Escape
//! clears it before it backs out of the screen.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Datelike as _, Local};
use gpui::{
    Animation, AnimationExt as _, AnyElement, ClickEvent, Context, ElementId, Entity, FocusHandle,
    FontWeight, IntoElement, KeyDownEvent, Keystroke, Modifiers, ObjectFit, ParentElement as _,
    Render, RetainAllImageCache, Role, ScrollHandle, SharedString, StyledImage as _, Window, div,
    ease_out_quint, img, point, prelude::*, rgba,
};
use rapidcap_capture::{CaptureCommand, CaptureEvent, write_clipboard_file};

use crate::controller::AppController;
use crate::i18n::t;
use crate::icons::Icon;
use crate::motion;
use crate::platform::{open_path, reveal_path, shortcut_label};
use crate::preview::{self, PreviewEvent};
use crate::settings_view::command_name;
use crate::theme;
use crate::thumbs::{self, Thumb};
use crate::window::{EscapeAction, middle_trim};

/// How many tiles the grid will draw.
///
/// Twenty rows of three. Past that this would need to recycle its rows, and a
/// screen called Recent captures that reaches back two hundred captures is not
/// the screen anyone wanted - the folder is one click away in the titlebar.
const RECENT: usize = 60;

const COLUMNS: usize = 3;

/// The segmented filter track: 24px slots inside a 2px inset, like the Mac's
/// `.segmented` picker. The track is one capsule, not four separate pills.
const SEG_SLOT_H: f32 = 24.0;
const SEG_PAD: f32 = 2.0;
const SEG_SLOT_PX: f32 = 10.0;
const HEADER_H: f32 = SEG_SLOT_H + 2.0 * SEG_PAD;
/// The Mac's grid spacing, both ways, and the filter row's gap above it.
const GRID_GAP: f32 = 10.0;

const THUMB_H: f32 = 92.0;
/// A tile, edge to edge. Borderless glass, so thumb and meta are the whole of it.
///
/// Pinned rather than left to the two text lines, so a font substitution that
/// grows a line cannot push the timestamp out of the tile. Each line gets an
/// explicit line height for the same reason.
pub const TILE_H: f32 = 135.0;
/// The name line, and the timestamp under it: 11.5px and 10.5px text.
const NAME_LINE: f32 = 14.0;
const WHEN_LINE: f32 = 13.0;
/// Kind badge: inset from the thumbnail's top-left corner, and its capsule.
const BADGE_INSET: f32 = 5.0;
const BADGE_H: f32 = 14.0;
const BADGE_PX: f32 = 5.0;
const META_PY: f32 = 7.0;
const META_PX: f32 = 9.0;
const META_GAP: f32 = 2.0;

const ACTION: f32 = 28.0;
const ACTION_GLYPH: f32 = 11.0;
const ACTION_GAP: f32 = 4.0;

/// Characters a tile name can show. A tile is about 165px wide, less 9px of
/// padding on each side: 147px. 11.5px text runs about six and a half pixels
/// a character, so 22 fits with room for wider fonts.
const NAME_MAX: usize = 22;
/// What a trim keeps of the tail: `a7Kq.png`, the extension plus the guard.
const NAME_TAIL: usize = 8;

/// The empty state's icon, and the width its hotkey rows stop at.
const EMPTY_ICON: f32 = 22.0;
const KEYS_MAX_W: f32 = 220.0;
const KBD_H: f32 = 18.0;

/// Below this much free space on the capture drive the header warns. Two
/// gigabytes is a few minutes of video at the bitrates the recorder uses.
const LOW_DISK: u64 = 2 * 1024 * 1024 * 1024;

/// The inline delete confirm's buttons.
const CONFIRM_H: f32 = 20.0;
const CONFIRM_PX: f32 = 8.0;

/// What the gallery knows how to show.
///
/// The extension is the whole of it, which is what makes the filters free: the
/// screenshot pipeline switches PNG to JPEG above its threshold, so both
/// extensions land under Images without either one being recorded anywhere.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Png,
    Jpg,
    Mp4,
    Gif,
}

impl Kind {
    pub(crate) fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpg),
            "mp4" => Some(Self::Mp4),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    /// The badge in the thumbnail's corner. Upper case in the source rather
    /// than uppercased at the call site: it is a file format, not a label.
    /// The Mac's badge: motion only. A still image needs no label.
    fn badge(self) -> Option<&'static str> {
        match self {
            Self::Png | Self::Jpg => None,
            Self::Mp4 => Some("VIDEO"),
            Self::Gif => Some("GIF"),
        }
    }
}

/// The four chips above the grid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Filter {
    All,
    Images,
    Video,
    Gif,
}

impl Filter {
    const ALL: [Self; 4] = [Self::All, Self::Images, Self::Video, Self::Gif];

    fn label(self) -> &'static str {
        match self {
            Self::All => t("All"),
            Self::Images => t("Images"),
            Self::Video => "Video",
            Self::Gif => "GIF",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::All => "filter-all",
            Self::Images => "filter-images",
            Self::Video => "filter-video",
            Self::Gif => "filter-gif",
        }
    }

    fn accepts(self, kind: Kind) -> bool {
        match self {
            Self::All => true,
            Self::Images => matches!(kind, Kind::Png | Kind::Jpg),
            Self::Video => kind == Kind::Mp4,
            Self::Gif => kind == Kind::Gif,
        }
    }
}

/// One file in the folder.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Capture {
    path: PathBuf,
    name: SharedString,
    kind: Kind,
    modified: SystemTime,
    /// `None` while the cache is still working through the folder, and forever
    /// for a file that could not be read.
    thumb: Option<Thumb>,
}

/// What a pending delete is about to remove.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Confirm {
    One(PathBuf),
    Selected,
}

/// Case-insensitive file-name match; an empty query matches everything.
fn matches(name: &str, query: &str) -> bool {
    query.is_empty() || name.to_lowercase().contains(&query.to_lowercase())
}

pub struct GalleryView {
    controller: Entity<AppController>,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    filter: Filter,
    captures: Vec<Capture>,
    /// Which tile the pointer is over, and therefore which one is showing its
    /// three actions.
    ///
    /// State rather than `group_hover` because the actions have to be gone, not
    /// transparent: an invisible Delete sitting over a thumbnail that opens on
    /// click is the one bug on this screen that cannot be undone by the person
    /// who hit it.
    hovered: Option<usize>,
    /// False until the first listing lands. The empty state is a claim about
    /// the folder, and claiming it before anything has been read would flash
    /// "No captures yet" over a folder with two hundred files in it.
    loaded: bool,
    /// Bumped by every [`Self::reload`], so the thumbnails of a listing that
    /// has already been replaced land on nothing instead of on the new one.
    generation: u64,
    /// Captures already in the Recycle Bin whose tile is still fading out.
    /// By path, because a delete shifts every index behind it.
    leaving: HashSet<PathBuf>,
    /// The search box's text, matched against file names.
    query: String,
    search_focus: FocusHandle,
    /// Ctrl/Shift-click selection, by path. Cleared whenever the filter or
    /// the search changes, so it never holds a tile nobody can see.
    selected: HashSet<PathBuf>,
    /// Where a Shift-click range starts.
    anchor: Option<PathBuf>,
    /// A delete waiting on its inline Yes.
    confirm: Option<Confirm>,
    /// The capture drive has less than [`LOW_DISK`] free.
    low_disk: bool,
    /// Decoded thumbnails, dropped when the gallery is left.
    thumbs: Entity<RetainAllImageCache>,
    _controller: gpui::Subscription,
    _saved: gpui::Subscription,
    /// Hears the preview window's deletes, so a capture trashed there fades
    /// out of the grid the same way one trashed from its tile does.
    _preview: Option<gpui::Subscription>,
}

impl GalleryView {
    pub fn new(cx: &mut Context<Self>, controller: Entity<AppController>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            thumbs: RetainAllImageCache::new(cx),
            scroll: ScrollHandle::new(),
            filter: Filter::All,
            captures: Vec::new(),
            hovered: None,
            loaded: false,
            generation: 0,
            leaving: HashSet::new(),
            query: String::new(),
            search_focus: cx.focus_handle(),
            selected: HashSet::new(),
            anchor: None,
            confirm: None,
            low_disk: false,
            _controller: cx.observe(&controller, |_, _, cx| cx.notify()),
            // A capture that lands while the grid is up belongs at the front of
            // it. Guarded on `loaded`, so a folder nobody has opened the
            // gallery on is not re-read once per screenshot.
            _saved: cx.subscribe(&controller, |this, _, event: &CaptureEvent, cx| {
                if this.loaded && matches!(event, CaptureEvent::OutputSaved(_)) {
                    this.reload(cx);
                }
            }),
            _preview: None,
            controller,
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Free the decoded thumbnails; the next visit decodes them again.
    pub fn forget_thumbs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.thumbs
            .update(cx, |thumbs, cx| thumbs.clear(window, cx));
    }

    /// Re-read the folder, then fill in its thumbnails.
    ///
    /// Off the main thread, every time. A `read_dir` over a capture folder is
    /// microseconds on a local disk and a stall on a mapped drive, and the
    /// difference is not something this screen gets to find out on the frame it
    /// is drawing.
    ///
    /// The listing is published on its own, before a single thumbnail has been
    /// read, and each thumbnail is published as it arrives. A first look at a
    /// folder of sixty clips is a minute of `ffmpeg`; the grid is drawn,
    /// scrollable, and clickable for all of it.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let paths = self.controller.read(cx).paths().clone();
        let root = paths.capture_root.clone();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let (captures, low_disk) = cx
                .background_spawn(async move {
                    let low = free_space(&root).is_some_and(|free| free < LOW_DISK);
                    (read_folder(&root, RECENT), low)
                })
                .await;
            let wanted: Vec<(PathBuf, SystemTime, Kind)> = captures
                .iter()
                .map(|capture| (capture.path.clone(), capture.modified, capture.kind))
                .collect();
            let live: Vec<u64> = wanted
                .iter()
                .map(|(path, modified, _)| thumbs::key(path, *modified))
                .collect();
            let current = this.update(cx, |this, cx| {
                // A slower, older scan must not overwrite a newer one.
                if this.generation != generation {
                    return false;
                }
                // A tile that is fading out stays out: its file is in the
                // Recycle Bin, and a listing that raced the delete must not
                // bring it back.
                this.captures = captures
                    .into_iter()
                    .filter(|capture| !this.leaving.contains(&capture.path))
                    .collect();
                // A selection must never name a file the list no longer shows:
                // bulk Delete would trash it unseen.
                let listed: HashSet<&PathBuf> =
                    this.captures.iter().map(|capture| &capture.path).collect();
                this.selected.retain(|path| listed.contains(path));
                this.loaded = true;
                this.low_disk = low_disk;
                cx.notify();
                true
            })?;
            // A stale scan must not sweep: its `live` set would drop the
            // newer listing's thumbnails.
            if !current {
                return anyhow::Ok(());
            }

            // The cache is handed to the background and handed back, one
            // capture at a time, so that the main thread gets a turn between
            // any two of them.
            let dir = paths.thumb_dir.clone();
            let mut cache = cx
                .background_spawn(async move { thumbs::Cache::open(&dir) })
                .await;
            for (path, modified, kind) in wanted {
                let (thumb, path, returned) = cx
                    .background_spawn(async move {
                        let thumb = cache.thumb(&path, modified, kind);
                        (thumb, path, cache)
                    })
                    .await;
                cache = returned;
                let Some(thumb) = thumb else { continue };
                this.update(cx, |this, cx| this.fill(generation, &path, thumb, cx))?;
            }

            // Whatever is left over belongs to a capture that has been deleted,
            // renamed, or written over since the last time the gallery ran.
            cx.background_spawn(async move { cache.sweep(&live) }).await;
            anyhow::Ok(())
        })
        .detach();
    }

    /// Hang a finished thumbnail on its tile.
    ///
    /// By path rather than by index: a delete during the pass shifts every
    /// index behind it, and hanging a thumbnail on the wrong tile is worse
    /// than hanging it on none.
    fn fill(&mut self, generation: u64, path: &Path, thumb: Thumb, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        let Some(capture) = self.captures.iter_mut().find(|c| c.path == path) else {
            return;
        };
        capture.thumb = Some(thumb);
        cx.notify();
    }

    fn choose(&mut self, filter: Filter, cx: &mut Context<Self>) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        self.reset_view(cx);
    }

    /// After the filter or the search changes: the tile under the pointer is
    /// a different tile now, or no tile at all, and a selection of tiles that
    /// may no longer be shown is not one a bulk delete should act on.
    fn reset_view(&mut self, cx: &mut Context<Self>) {
        self.hovered = None;
        self.selected.clear();
        self.anchor = None;
        self.confirm = None;
        self.scroll.set_offset(gpui::Point::default());
        cx.notify();
    }

    /// The captures the current filter and search let through, with their
    /// index in [`Self::captures`].
    fn visible(&self) -> Vec<(usize, &Capture)> {
        self.captures
            .iter()
            .enumerate()
            .filter(|(_, capture)| {
                self.filter.accepts(capture.kind) && matches(&capture.name, &self.query)
            })
            .collect()
    }

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.query != query {
            self.query = query;
            self.reset_view(cx);
        }
    }

    /// A key typed into the search box. Plain text, Backspace, Ctrl+Backspace
    /// to clear, and Ctrl+V to paste the first line of the clipboard.
    fn type_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let mods = &keystroke.modifiers;
        let mut query = self.query.clone();
        match keystroke.key.as_str() {
            "backspace" if mods.control => query.clear(),
            "backspace" => {
                query.pop();
            }
            "v" if mods.control => {
                let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
                    return;
                };
                query.push_str(text.lines().next().unwrap_or_default().trim());
            }
            _ if mods.control || mods.alt || mods.platform || mods.function => return,
            _ => match &keystroke.key_char {
                Some(text) if !text.chars().any(char::is_control) => query.push_str(text),
                _ => return,
            },
        }
        self.set_query(query, cx);
    }

    /// A single click on a tile. Plain selects nothing but sets the Shift
    /// anchor; Ctrl toggles one; Shift takes the visible run from the anchor.
    fn select(&mut self, path: &Path, modifiers: Modifiers, cx: &mut Context<Self>) {
        self.confirm = None;
        if modifiers.shift
            && let Some(anchor) = &self.anchor
        {
            let order: Vec<PathBuf> = self.visible().iter().map(|(_, c)| c.path.clone()).collect();
            let from = order.iter().position(|p| p == anchor);
            let to = order.iter().position(|p| p == path);
            if let (Some(from), Some(to)) = (from, to) {
                if !modifiers.control {
                    self.selected.clear();
                }
                self.selected
                    .extend(order[from.min(to)..=from.max(to)].iter().cloned());
                cx.notify();
                return;
            }
        }
        if modifiers.control {
            if !self.selected.remove(path) {
                self.selected.insert(path.to_path_buf());
            }
        } else {
            self.selected.clear();
        }
        self.anchor = Some(path.to_path_buf());
        cx.notify();
    }

    fn ask(&mut self, confirm: Confirm, cx: &mut Context<Self>) {
        self.confirm = Some(confirm);
        cx.notify();
    }

    /// Escape peels one layer: a pending confirm, then the search, then the
    /// selection. With none of them it goes on to the window, which backs out.
    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.confirm.take().is_some() {
            cx.notify();
        } else if !self.query.is_empty() {
            self.set_query(String::new(), cx);
        } else if !self.selected.is_empty() {
            self.selected.clear();
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    /// The confirmed delete: what [`Confirm`] names, to the Recycle Bin.
    fn confirmed(&mut self, cx: &mut Context<Self>) {
        let paths = match self.confirm.take() {
            Some(Confirm::One(path)) => vec![path],
            Some(Confirm::Selected) => self.selected.drain().collect(),
            None => return,
        };
        self.delete(paths, cx);
        cx.notify();
    }

    fn hover(&mut self, index: usize, hovered: bool, cx: &mut Context<Self>) {
        // Leaving one tile and entering the next arrive in that order, so a
        // leave that names a tile we are no longer on has already been
        // superseded and must not clear the new one.
        let next = if hovered {
            Some(index)
        } else if self.hovered == Some(index) {
            None
        } else {
            return;
        };
        if self.hovered != next {
            self.hovered = next;
            cx.notify();
        }
    }

    /// Show the capture in RapidCap's own preview window.
    ///
    /// Both the tile and the panel's saved chip come through here, so a delete
    /// made in the preview always reaches the one grid that has to fade it. A
    /// preview that cannot open falls back to the system app rather than to
    /// nothing, which is what opening a capture did before the preview existed.
    pub(crate) fn open(&mut self, path: &Path, cx: &mut Context<Self>) {
        let thumb_dir = self.controller.read(cx).paths().thumb_dir.clone();
        match preview::open_preview(cx, path, &thumb_dir) {
            Ok(preview) => {
                self._preview = Some(cx.subscribe(
                    &preview,
                    |this, _, PreviewEvent::Deleted(path), cx| {
                        if this.captures.iter().any(|capture| &capture.path == path) {
                            this.leave(path.clone(), cx);
                        }
                    },
                ));
            }
            Err(error) => {
                tracing::error!(%error, path = %path.display(), "open capture preview");
                if let Err(error) = open_path(path) {
                    tracing::error!(%error, path = %path.display(), "open capture");
                }
            }
        }
    }

    /// Delete to the Recycle Bin, and fade the tiles out.
    ///
    /// The tile goes without waiting for a re-listing: the grid reflows under
    /// the pointer either way, and doing it after a short fade rather than
    /// after a round trip to the disk is the difference between a delete and a
    /// delay. A failed delete keeps its tile, which is the only honest answer.
    fn delete(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in paths {
            if self.leaving.contains(&path) {
                continue;
            }
            let task = crate::trash::trash_capture(&path, cx);
            cx.spawn(async move |this, cx| match task.await {
                Ok(()) => {
                    let _ = this.update(cx, |this, cx| this.leave(path, cx));
                }
                Err(error) => tracing::error!(%error, path = %path.display(), "delete capture"),
            })
            .detach();
        }
    }

    /// Mark a tile as leaving, and drop it once its fade has run.
    fn leave(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.leaving.insert(path.clone()) {
            return;
        }
        self.hovered = None;
        self.selected.remove(&path);
        if self.confirm == Some(Confirm::One(path.clone())) {
            self.confirm = None;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion::TILE_LEAVE).await;
            this.update(cx, |this, cx| {
                this.leaving.remove(&path);
                this.captures.retain(|capture| capture.path != path);
                cx.notify();
            })
        })
        .detach();
    }
}

/// Everything under `root` the gallery knows how to draw, newest first.
///
/// Captures are saved into one `YYYY-MM` folder per month, never into `root`
/// itself, so the listing reads `root` and the folders directly under it. One
/// level only: that is the whole layout the app writes, and a deeper walk would
/// wander into whatever the user filed there by hand.
///
/// A file that cannot be stat'd is dropped rather than sorted to one end: it is
/// mid-write, or gone between the listing and the stat, and either way it has
/// no place in a list ordered by when it was written.
fn read_folder(root: &Path, limit: usize) -> Vec<Capture> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let entries: Vec<std::fs::DirEntry> = entries.flatten().collect();
    let months: Vec<std::fs::DirEntry> = entries
        .iter()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| std::fs::read_dir(entry.path()).ok())
        .flat_map(|month| month.flatten())
        .collect();
    let mut captures: Vec<Capture> = entries
        .into_iter()
        .chain(months)
        .filter_map(|entry| {
            let path = entry.path();
            let kind = Kind::of(&path)?;
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() {
                return None;
            }
            Some(Capture {
                name: SharedString::from(path.file_name()?.to_string_lossy().into_owned()),
                modified: metadata.modified().ok()?,
                thumb: None,
                kind,
                path,
            })
        })
        .collect();
    captures.sort_by_key(|capture| std::cmp::Reverse(capture.modified));
    captures.truncate(limit);
    captures
}

/// How long ago a capture landed, in the units someone reads at a glance.
///
/// The switch from hours to a date is the calendar day, not 24 elapsed hours: a
/// capture taken at 23:50 reads "Yesterday" at 00:10, which is what it is, and
/// "0 h ago" is what a duration would have called it.
///
/// A file dated in the future - a clock correction, or a copy off a machine
/// running fast - reads "Just now" rather than a negative count.
fn when_label(modified: SystemTime, now: DateTime<Local>) -> String {
    let at: DateTime<Local> = modified.into();
    let elapsed = now.signed_duration_since(at);
    if elapsed.num_minutes() < 1 {
        return t("Just now").to_string();
    }
    if elapsed.num_minutes() < 60 {
        return t("{n} min ago").replace("{n}", &elapsed.num_minutes().to_string());
    }
    let days = now
        .date_naive()
        .signed_duration_since(at.date_naive())
        .num_days();
    match days {
        0 => t("{n} h ago").replace("{n}", &elapsed.num_hours().to_string()),
        1 => t("Yesterday").to_string(),
        _ if at.year() == now.year() => at.format("%-d %b").to_string(),
        _ => at.format("%-d %b %Y").to_string(),
    }
}

impl Render for GalleryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Local::now();
        let filter = self.filter;
        let visible = self.visible();
        let empty = self.loaded && visible.is_empty();

        div()
            .id("gallery")
            .accessibility_id("rapidcap.gallery")
            .role(Role::Group)
            .aria_label(t("Recent captures"))
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(theme::u(theme::SPACE_8))
            .p(theme::u(theme::SPACE_12))
            .on_action(cx.listener(|this, _: &EscapeAction, _, cx| this.escape(cx)))
            // A focused tile with no selection handles its own Delete key; a
            // selection is asked about from anywhere in the gallery.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "delete" && !this.selected.is_empty() {
                    cx.stop_propagation();
                    this.ask(Confirm::Selected, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .h(theme::u(HEADER_H))
                    .items_center()
                    .gap(theme::u(theme::SPACE_8))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(theme::u(SEG_PAD))
                            .p(theme::u(SEG_PAD))
                            .rounded_full()
                            .bg(theme::glass())
                            .children(Filter::ALL.into_iter().map(|choice| {
                                filter_chip(choice, choice == filter).on_click(
                                    cx.listener(move |this, _, _, cx| this.choose(choice, cx)),
                                )
                            })),
                    )
                    .child(self.search_box(window, cx))
                    .child(if self.confirm == Some(Confirm::Selected) {
                        self.bulk_confirm(cx)
                    } else {
                        div()
                            .flex_none()
                            .text_size(theme::u(theme::TEXT_CAPTION))
                            .font_weight(FontWeight::MEDIUM)
                            .font_features(theme::tabular())
                            .text_color(theme::text_secondary())
                            // Blank until the first scan lands: "0 captures"
                            // mid-scan read as an empty folder.
                            .when(self.loaded, |label| label.child(count_label(visible.len())))
                            .into_any_element()
                    }),
            )
            .children(self.low_disk.then(low_disk_chip))
            .children(empty.then(|| self.empty_state(filter, cx)))
            .children((!empty).then(|| {
                div()
                    .id("gallery-grid")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .gap(theme::u(GRID_GAP))
                    .children(visible.chunks(COLUMNS).map(|row| {
                        div()
                            .flex()
                            .flex_none()
                            .gap(theme::u(GRID_GAP))
                            .children(
                                row.iter()
                                    .map(|(index, capture)| self.tile(*index, capture, now, cx)),
                            )
                            // A last row of one must not draw one tile three
                            // columns wide. The spacers hold the other two.
                            .children((row.len()..COLUMNS).map(|_| div().flex_1().min_w_0().h_0()))
                    }))
            }))
    }
}

impl GalleryView {
    fn tile(
        &self,
        index: usize,
        capture: &Capture,
        now: DateTime<Local>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = capture.path.clone();
        let name = capture.name.clone();
        // A leaving tile is already in the Recycle Bin: no actions, no open,
        // and no second delete while it fades.
        let leaving = self.leaving.contains(&capture.path);
        let hovered = !leaving && self.hovered == Some(index);
        let confirming = !leaving && self.confirm == Some(Confirm::One(capture.path.clone()));
        let selected = self.selected.contains(&capture.path);
        let tile = div()
            .id(("tile", index))
            .accessibility_id(format!("rapidcap.gallery.{index}"))
            .key_context("RapidCapTile")
            .focusable()
            .tab_stop(true)
            .role(Role::Button)
            .aria_label(name.clone())
            .aria_keyshortcuts("Enter Space")
            .relative()
            .flex_1()
            .min_w_0()
            .h(theme::u(TILE_H))
            .overflow_hidden()
            .rounded(theme::u(theme::RADIUS))
            .bg(theme::glass())
            .when(hovered, |tile| tile.shadow(hover_shadow()))
            .when(selected, |tile| {
                tile.border_2().border_color(theme::accent())
            })
            .when(!leaving, |tile| tile.cursor_pointer())
            .focus_visible(|style| style.border_1().border_color(theme::accent()))
            .when(!leaving, |tile| {
                tile.on_hover(
                    cx.listener(move |this, hovered: &bool, _, cx| this.hover(index, *hovered, cx)),
                )
                // Double-click opens, as on the Mac; a single click selects,
                // with Ctrl and Shift for more than one. Enter and Space
                // still open from the keyboard.
                .on_click({
                    let path = path.clone();
                    cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.is_keyboard() || event.click_count() >= 2 {
                            this.open(&path, cx)
                        } else {
                            this.select(&path, event.modifiers(), cx)
                        }
                    })
                })
                .on_key_down({
                    let path = path.clone();
                    cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "delete" && this.selected.is_empty() {
                            cx.stop_propagation();
                            this.ask(Confirm::One(path.clone()), cx);
                        }
                    })
                })
            })
            .child(
                div()
                    .relative()
                    .h(theme::u(THUMB_H))
                    // The flat tone is the background, not a fallback: it is
                    // what a tile shows while its thumbnail is still being
                    // made, and what it keeps if the file cannot be read.
                    .bg(rgba(0xffffff0d))
                    .children(capture.thumb.as_ref().map(|thumb| {
                        img(thumb.image.clone())
                            .image_cache(&self.thumbs)
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(ObjectFit::Cover)
                    }))
                    // The badge steps aside while the actions are up. Left in
                    // place it sat under the action scrim as a dimmed ghost.
                    .children(
                        capture
                            .kind
                            .badge()
                            .filter(|_| !hovered && !confirming)
                            .map(|badge| {
                                div()
                                    .absolute()
                                    .left(theme::u(BADGE_INSET))
                                    .top(theme::u(BADGE_INSET))
                                    .h(theme::u(BADGE_H))
                                    .px(theme::u(BADGE_PX))
                                    .flex()
                                    .items_center()
                                    .rounded_full()
                                    .bg(theme::hud_glass())
                                    .text_size(theme::u(theme::TEXT_CAPTION))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme::text_primary())
                                    .child(badge)
                            }),
                    )
                    .children((hovered && !confirming).then(|| self.actions(index, &path, cx)))
                    .children(confirming.then(|| self.tile_confirm(index, cx))),
            )
            .child(
                div()
                    .py(theme::u(META_PY))
                    .px(theme::u(META_PX))
                    .child(
                        // One line, always. The trim above is sized for the
                        // fonts it was measured against; on anything wider the
                        // tail is clipped with an ellipsis instead of the name
                        // wrapping and shoving the timestamp out of the tile.
                        div()
                            .truncate()
                            .text_size(theme::u(theme::TEXT_SECONDARY))
                            .font_weight(FontWeight::MEDIUM)
                            .line_height(theme::u(NAME_LINE))
                            .text_color(theme::text_label())
                            .child(middle_trim(&name, NAME_MAX, NAME_TAIL)),
                    )
                    .child(
                        div()
                            .mt(theme::u(META_GAP))
                            .text_size(theme::u(theme::TEXT_CAPTION))
                            .line_height(theme::u(WHEN_LINE))
                            .text_color(theme::text_secondary())
                            .child(when_label(capture.modified, now)),
                    ),
            );
        if !leaving {
            return tile.into_any_element();
        }
        // Keyed by path, not index: a second delete during this fade shifts
        // the index, and a changed id would restart the animation.
        tile.with_animation(
            ElementId::Name(capture.path.to_string_lossy().into_owned().into()),
            Animation::new(motion::TILE_LEAVE).with_easing(ease_out_quint()),
            |tile, delta| tile.opacity(1.0 - delta),
        )
        .into_any_element()
    }

    /// Copy, Show in folder and Delete, over the thumbnail.
    fn actions(&self, index: usize, path: &Path, cx: &mut Context<Self>) -> AnyElement {
        let copy = path.to_path_buf();
        let reveal = path.to_path_buf();
        let gone = path.to_path_buf();
        let edit = path.to_path_buf();
        let image = matches!(Kind::of(path), Some(Kind::Png | Kind::Jpg));
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(theme::u(THUMB_H))
            .flex()
            .items_center()
            .justify_center()
            .gap(theme::u(ACTION_GAP))
            .bg(rgba(0x00000059))
            .child(
                tile_action(("tile-copy", index), t("Copy"), Icon::Copy, false).on_click(
                    cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        copy_capture(&copy);
                    }),
                ),
            )
            .children(image.then(|| {
                tile_action(("tile-edit", index), t("Edit"), Icon::Pencil, false).on_click(
                    cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        if let Err(error) = crate::editor::open_editor(&edit, cx) {
                            tracing::error!(%error, path = %edit.display(), "open editor");
                        }
                    }),
                )
            }))
            .child(
                tile_action(
                    ("tile-reveal", index),
                    t("Show in folder"),
                    Icon::Folder,
                    false,
                )
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    reveal_capture(&reveal);
                })),
            )
            .child(
                tile_action(
                    ("tile-delete", index),
                    t("Move to Recycle Bin"),
                    Icon::Delete,
                    true,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.ask(Confirm::One(gone.clone()), cx);
                })),
            )
            .into_any_element()
    }

    /// "Delete?" Yes / No over the thumbnail, instead of the hover actions.
    fn tile_confirm(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(theme::u(THUMB_H))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme::u(ACTION_GAP))
            .bg(rgba(0x000000a6))
            .child(
                div()
                    .text_size(theme::u(theme::TEXT_CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_primary())
                    .child(t("Delete?")),
            )
            .child(self.confirm_buttons(("tile-yes", index), ("tile-no", index), cx))
            .into_any_element()
    }

    /// "Delete 3?" Yes / No in the header, for a selection.
    fn bulk_confirm(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::u(ACTION_GAP))
            .child(
                div()
                    .text_size(theme::u(theme::TEXT_CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_primary())
                    .child(t("Delete {n}?").replace("{n}", &self.selected.len().to_string())),
            )
            .child(self.confirm_buttons(("bulk-yes", 0), ("bulk-no", 0), cx))
            .into_any_element()
    }

    fn confirm_buttons(
        &self,
        yes: (&'static str, usize),
        no: (&'static str, usize),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .gap(theme::u(ACTION_GAP))
            .child(confirm_button(yes, t("Yes"), true).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.confirmed(cx);
                },
            )))
            .child(confirm_button(no, t("No"), false).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.confirm = None;
                    cx.notify();
                },
            )))
    }

    /// Type-to-search over file names. Not a full text field: no caret
    /// movement or selection, which a box this short does not need.
    fn search_box(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.search_focus.is_focused(window);
        div()
            .id("gallery-search")
            .accessibility_id("rapidcap.gallery.search")
            .track_focus(&self.search_focus)
            .tab_stop(true)
            .role(Role::SearchInput)
            .aria_label(t("Search captures"))
            .flex_1()
            .min_w_0()
            .h(theme::u(HEADER_H))
            .px(theme::u(SEG_SLOT_PX))
            .flex()
            .items_center()
            .gap(theme::u(1.0))
            .overflow_hidden()
            .rounded_full()
            .bg(theme::glass())
            .cursor_text()
            .border_1()
            .border_color(if focused {
                theme::accent()
            } else {
                gpui::transparent_black()
            })
            .text_size(theme::u(theme::TEXT_CAPTION))
            .on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.search_focus.focus(window, cx)),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                cx.stop_propagation();
                this.type_key(&event.keystroke, cx);
            }))
            .child(if self.query.is_empty() {
                div()
                    .truncate()
                    .text_color(theme::text_secondary())
                    .child(t("Search"))
            } else {
                div()
                    .truncate()
                    .text_color(theme::text_label())
                    .child(self.query.clone())
            })
            .children(focused.then(|| {
                div()
                    .flex_none()
                    .w(gpui::px(1.0))
                    .h(theme::u(12.0))
                    .bg(theme::text_primary())
            }))
    }

    /// What the folder says before anything has been captured into it.
    ///
    /// Recessed, because it is a container with nothing in it rather than a
    /// card that can be pressed, and it spends its space teaching the three
    /// hotkeys rather than apologising for being empty.
    /// What the grid says before there is anything to show. Two cases: no
    /// captures at all, which teaches the hotkeys, and a filter that hides
    /// every capture there is, which says so instead.
    fn empty_state(&self, filter: Filter, cx: &mut Context<Self>) -> AnyElement {
        let folder = home_relative(&self.controller.read(cx).paths().capture_root);
        let filtered =
            (filter != Filter::All || !self.query.is_empty()) && !self.captures.is_empty();
        // The three the design lists, in its order: the two screenshots and the
        // video. Straight off the same table the panel reads, so a chord the
        // machine could not register is not taught here as if it worked.
        let taught = [
            CaptureCommand::CaptureRegion,
            CaptureCommand::CaptureActiveWindow,
            CaptureCommand::ToggleVideo,
        ];
        // Fills the body and centres its content, so no dead band of
        // background is left under it.
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme::u(4.0))
            .px(theme::u(16.0))
            .py(theme::u(10.0))
            .rounded(theme::u(theme::RADIUS))
            .bg(theme::glass())
            .child(
                if filtered {
                    Icon::Filter
                } else {
                    Icon::Viewfinder
                }
                .element(theme::u(EMPTY_ICON), theme::text_secondary()),
            )
            .child(
                div()
                    .mt(theme::u(2.0))
                    .text_size(theme::u(theme::TEXT_HEADING))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_label())
                    .child(if filtered {
                        t("No captures match this filter")
                    } else {
                        t("No captures yet")
                    }),
            )
            .children((!filtered).then(|| {
                // Head-truncated on the Mac; one line here, clipped at the end.
                div()
                    .max_w_full()
                    .truncate()
                    .text_size(theme::u(theme::TEXT_CAPTION))
                    .text_color(theme::text_secondary())
                    .child(format!("{} {folder}", t("Saved to")))
            }))
            .children((!filtered).then(|| {
                div()
                    .mt(theme::u(6.0))
                    .w_full()
                    .max_w(theme::u(KEYS_MAX_W))
                    .flex()
                    .flex_col()
                    .gap(theme::u(3.0))
                    .children(taught.into_iter().filter_map(|command| {
                        let binding = shortcut_label(command)?;
                        // The action on the left, the chord on the right. The
                        // spec's own label is the chord again, so a row built
                        // from it read `⌥E … ⌥E`.
                        Some(key_row(command_name(command).into(), binding))
                    }))
            }))
            .into_any_element()
    }
}

/// A folder as the empty state names it: from the home folder down.
///
/// The full path is the user's own name followed by four folders everyone has,
/// and at 250px wide it broke in the middle of a component. `~/Documents/...`
/// on macOS and `Documents\...` on Windows say the same thing in the part of
/// the line that wraps cleanly.
pub(crate) fn home_relative(path: &Path) -> String {
    let Some(rest) =
        std::env::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf))
    else {
        return path.display().to_string();
    };
    if cfg!(target_os = "macos") {
        format!("~/{}", rest.display())
    } else {
        rest.display().to_string()
    }
}

fn filter_chip(filter: Filter, on: bool) -> gpui::Stateful<gpui::Div> {
    let chip = div()
        .id(filter.id())
        .accessibility_id(format!("rapidcap.{}", filter.id()))
        .key_context("RapidCapFilter")
        .focusable()
        .tab_stop(true)
        .role(Role::Tab)
        .aria_label(filter.label())
        .aria_selected(on)
        .aria_keyshortcuts("Enter Space")
        .h(theme::u(SEG_SLOT_H))
        .px(theme::u(SEG_SLOT_PX))
        .flex()
        .flex_none()
        .items_center()
        .rounded_full()
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .focus_visible(|style| style.border_1().border_color(theme::accent()));
    // One `hover` call per element: GPUI panics on a second, so the on state
    // picks its own rather than layering a second rule over the off one.
    let chip = if on {
        chip.bg(theme::glass_hover())
            .text_color(theme::text_primary())
    } else {
        chip.text_color(theme::text_secondary())
            .hover(|style| style.bg(theme::glass()))
    };
    chip.child(filter.label())
}

/// "12 captures", or "1 capture": what the current filter shows.
fn count_label(n: usize) -> String {
    if n == 1 {
        t("1 capture").to_owned()
    } else {
        format!("{n} {}", t("captures"))
    }
}

/// The Mac's lift under a hovered tile: 22% black, 12 blur, 5 down.
fn hover_shadow() -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        color: rgba(0x00000038).into(),
        offset: point(theme::u(0.0), theme::u(5.0)),
        blur_radius: theme::u(12.0),
        spread_radius: theme::u(0.0),
        inset: false,
    }]
}

fn confirm_button(
    id: (&'static str, usize),
    label: &'static str,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    let (bg, hover_bg) = if danger {
        (theme::danger(), theme::danger_hover())
    } else {
        (theme::thumb_action(), theme::thumb_action_hover())
    };
    div()
        .id(id)
        .accessibility_id(format!("rapidcap.{}.{}", id.0, id.1))
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label)
        .h(theme::u(CONFIRM_H))
        .px(theme::u(CONFIRM_PX))
        .flex()
        .items_center()
        .rounded_full()
        .bg(bg)
        .cursor_pointer()
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text_primary())
        .hover(move |style| style.bg(hover_bg))
        .focus_visible(|style| style.border_1().border_color(theme::accent()))
        .child(label)
}

pub(crate) fn low_disk_chip() -> gpui::Stateful<gpui::Div> {
    div()
        .id("low-disk")
        .accessibility_id("rapidcap.gallery.low-disk")
        .flex()
        .flex_none()
        .self_start()
        .items_center()
        .gap(theme::u(4.0))
        .h(theme::u(CONFIRM_H))
        .px(theme::u(CONFIRM_PX))
        .rounded_full()
        .bg(theme::warn_fill())
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::warn_text())
        .role(Role::Status)
        .child(Icon::Warning.element(theme::u(10.0), theme::warn()))
        .child(t("Low disk space"))
}

/// Bytes free to this user on the drive holding `path`, or on its nearest
/// existing ancestor (the capture folder may not exist yet).
#[cfg(windows)]
pub(crate) fn free_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;

    let dir = path.ancestors().find(|dir| dir.is_dir())?;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is NUL-terminated and outlives the call; `free` is a
    // valid out pointer; the two totals are optional and left null.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

#[cfg(not(windows))]
pub(crate) fn free_space(_path: &Path) -> Option<u64> {
    None
}

pub(crate) fn tile_action(
    id: (&'static str, usize),
    label: &'static str,
    icon: Icon,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    let hover_bg = if danger {
        theme::danger()
    } else {
        theme::thumb_action_hover()
    };
    div()
        .id(id)
        .accessibility_id(format!("rapidcap.{}.{}", id.0, id.1))
        .role(Role::Button)
        .aria_label(label)
        .size(theme::u(ACTION))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(theme::u(theme::RADIUS_PILL))
        .bg(theme::thumb_action())
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg))
        .child(icon.element(theme::u(ACTION_GLYPH), theme::text_label()))
}

/// Put the file itself on the clipboard, not its path: a capture is pasted
/// into a chat window far more often than into a shell.
pub(crate) fn copy_capture(path: &Path) {
    if let Err(error) = write_clipboard_file(path) {
        tracing::error!(%error, path = %path.display(), "copy capture");
    }
}

pub(crate) fn reveal_capture(path: &Path) {
    if let Err(error) = reveal_path(path) {
        tracing::error!(%error, path = %path.display(), "reveal capture");
    }
}

/// One `Capture region — Alt + E` line in the empty state.
fn key_row(label: String, binding: String) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(theme::u(10.0))
        .child(
            div()
                .text_size(theme::u(theme::TEXT_CAPTION))
                .text_color(theme::text_secondary())
                .child(label),
        )
        .child(
            div()
                .h(theme::u(KBD_H))
                .px(theme::u(6.0))
                .flex()
                .items_center()
                .rounded_full()
                .bg(rgba(0xffffff14))
                .text_size(theme::u(theme::TEXT_CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_label())
                .child(binding),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
    use std::time::Duration;

    fn write(root: &Path, name: &str) -> PathBuf {
        let path = root.join(name);
        std::fs::write(&path, b"x").unwrap();
        path
    }

    #[test]
    fn a_folder_lists_newest_first_and_ignores_what_it_cannot_show() {
        let root = tempfile::tempdir().unwrap();
        // Written oldest to newest, so the listing has to reverse them rather
        // than happening to agree with the directory order.
        for name in [
            "old.png",
            "notes.txt",
            "clip.mp4",
            "loop.gif",
            "shot.jpeg",
            "new.png",
        ] {
            write(root.path(), name);
            // Windows file times are coarse enough that six writes in a row can
            // share one timestamp, which would make the order arbitrary.
            std::thread::sleep(Duration::from_millis(12));
        }
        let captures = read_folder(root.path(), RECENT);
        let names: Vec<&str> = captures
            .iter()
            .map(|capture| capture.name.as_ref())
            .collect();
        assert_eq!(
            names,
            ["new.png", "shot.jpeg", "loop.gif", "clip.mp4", "old.png"],
            "notes.txt has no kind, so it is not a capture"
        );
        assert_eq!(
            captures[1].kind,
            Kind::Jpg,
            ".jpeg is a JPG, not a stranger"
        );
    }

    #[test]
    fn a_folder_that_is_not_there_is_an_empty_gallery() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("nope");
        assert!(read_folder(&missing, RECENT).is_empty());
    }

    #[test]
    fn captures_in_the_month_folders_are_listed() {
        // The app never saves into the root: every capture lands in a
        // `YYYY-MM` folder under it. A root-only listing showed "No captures
        // yet" over a folder full of them.
        let root = tempfile::tempdir().unwrap();
        let month = root.path().join("2026-11");
        std::fs::create_dir(&month).unwrap();
        write(&month, "shot.png");
        let deeper = month.join("filed-by-hand");
        std::fs::create_dir(&deeper).unwrap();
        write(&deeper, "ignored.png");
        let names: Vec<String> = read_folder(root.path(), RECENT)
            .iter()
            .map(|capture| capture.name.to_string())
            .collect();
        assert_eq!(names, ["shot.png"]);
    }

    #[test]
    fn the_grid_never_draws_more_than_it_promised() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..8 {
            write(root.path(), &format!("shot-{index}.png"));
        }
        assert_eq!(read_folder(root.path(), 3).len(), 3);
    }

    /// A gallery over a real folder, in a real window.
    ///
    /// Returns the folder the gallery will actually read, which is a pair of
    /// subdirectories under the documents root rather than the root itself.
    fn open(
        cx: &mut gpui::TestAppContext,
        documents: &Path,
    ) -> (gpui::VisualTestContext, Entity<GalleryView>, PathBuf) {
        // Every root is the tempdir, including the one the thumbnail cache
        // hangs off: a test that writes outside the directory it cleans up is
        // a test that litters the machine it runs on.
        let paths = rapidcap_capture::AppPaths::from_roots(documents, documents, documents);
        let root = paths.capture_root.clone();
        std::fs::create_dir_all(&root).unwrap();
        let controller =
            cx.new(|_| AppController::new(rapidcap_capture::Settings::default(), paths));
        let window = cx.update(|cx| {
            let controller = controller.clone();
            cx.open_window(Default::default(), |cx_window, cx| {
                let _ = cx_window;
                cx.new(|cx| GalleryView::new(cx, controller))
            })
            .unwrap()
        });
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut visual).unwrap();
        (visual, view, root)
    }

    #[gpui::test]
    fn a_folder_of_captures_paints_its_grid(cx: &mut gpui::TestAppContext) {
        let documents = tempfile::tempdir().unwrap();
        let (mut cx, view, root) = open(cx, documents.path());
        // Four, so the last row is short and has to be padded rather than
        // stretched - and one of each kind, so every badge and every filter is
        // exercised by the same draw.
        for name in ["a.png", "b.jpg", "c.mp4", "d.gif"] {
            write(&root, name);
        }

        view.update(&mut cx, |view, cx| view.reload(cx));
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |view, _| view.captures.len()), 4);

        // Hovering paints the scrim and its three buttons over the thumbnail,
        // which is the branch that carries every id built from an index.
        view.update(&mut cx, |view, cx| view.hover(0, true, cx));
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |view, _| view.hovered), Some(0));

        // Moving to the next tile: the enter arrives before the leave it
        // replaced, so the stale leave has to be dropped rather than obeyed or
        // the new tile loses the actions it just gained.
        view.update(&mut cx, |view, cx| {
            view.hover(1, true, cx);
            view.hover(0, false, cx);
        });
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |view, _| view.hovered), Some(1));

        view.update(&mut cx, |view, cx| view.hover(1, false, cx));
        assert_eq!(view.read_with(&cx, |view, _| view.hovered), None);

        // And a filter change drops it: the tile in that slot is a different
        // file now, or gone.
        view.update(&mut cx, |view, cx| {
            view.hover(0, true, cx);
            view.choose(Filter::Video, cx);
        });
        assert_eq!(view.read_with(&cx, |view, _| view.hovered), None);

        // Images takes both extensions the screenshot pipeline writes; the
        // other two chips take exactly one kind each.
        for (filter, expected) in [
            (Filter::All, 4),
            (Filter::Images, 2),
            (Filter::Video, 1),
            (Filter::Gif, 1),
        ] {
            view.update(&mut cx, |view, cx| view.choose(filter, cx));
            cx.run_until_parked();
            let shown = view.read_with(&cx, |view, _| {
                view.captures
                    .iter()
                    .filter(|capture| view.filter.accepts(capture.kind))
                    .count()
            });
            assert_eq!(shown, expected, "{filter:?}");
        }
    }

    #[test]
    fn search_matches_names_case_insensitively() {
        assert!(matches("Screenshot 2026.png", ""));
        assert!(matches("Screenshot 2026.png", "shot 20"));
        assert!(matches("Screenshot 2026.png", "SCREEN"));
        assert!(!matches("Screenshot 2026.png", "clip"));
    }

    #[cfg(windows)]
    #[test]
    fn free_space_reads_the_drive_of_a_missing_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_space(&dir.path().join("not/yet")).is_some_and(|free| free > 0));
    }

    #[gpui::test]
    fn search_selection_and_escape_peel_in_order(cx: &mut gpui::TestAppContext) {
        let documents = tempfile::tempdir().unwrap();
        let (mut cx, view, root) = open(cx, documents.path());
        for name in ["alpha.png", "beta.png", "Alpha clip.mp4"] {
            write(&root, name);
        }
        view.update(&mut cx, |view, cx| view.reload(cx));
        cx.run_until_parked();

        let names = |view: &GalleryView| -> Vec<String> {
            let mut names: Vec<String> = view
                .visible()
                .iter()
                .map(|(_, c)| c.name.to_string())
                .collect();
            names.sort();
            names
        };
        view.update(&mut cx, |view, cx| view.set_query("ALPHA".into(), cx));
        assert_eq!(
            view.read_with(&cx, |view, _| names(view)),
            ["Alpha clip.mp4", "alpha.png"]
        );
        view.update(&mut cx, |view, cx| view.choose(Filter::Images, cx));
        assert_eq!(view.read_with(&cx, |view, _| names(view)), ["alpha.png"]);
        view.update(&mut cx, |view, cx| view.choose(Filter::All, cx));

        // Shift takes the run between anchor and click; Ctrl toggles one.
        let order: Vec<PathBuf> = view.read_with(&cx, |view, _| {
            view.visible().iter().map(|(_, c)| c.path.clone()).collect()
        });
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        let ctrl = Modifiers {
            control: true,
            ..Default::default()
        };
        view.update(&mut cx, |view, cx| {
            view.select(&order[0], Modifiers::default(), cx);
            view.select(&order[1], shift, cx);
        });
        assert_eq!(view.read_with(&cx, |view, _| view.selected.len()), 2);
        view.update(&mut cx, |view, cx| view.select(&order[0], ctrl, cx));
        assert_eq!(view.read_with(&cx, |view, _| view.selected.len()), 1);

        // Escape: confirm first, then the search, then the selection.
        view.update(&mut cx, |view, cx| {
            view.ask(Confirm::Selected, cx);
            view.escape(cx);
        });
        let (confirm, query, selected) = view.read_with(&cx, |view, _| {
            (
                view.confirm.clone(),
                view.query.clone(),
                view.selected.len(),
            )
        });
        assert_eq!((confirm, query.as_str(), selected), (None, "ALPHA", 1));
        view.update(&mut cx, |view, cx| view.escape(cx));
        // Clearing the search also clears the selection it was made under.
        let (query, selected) =
            view.read_with(&cx, |view, _| (view.query.clone(), view.selected.len()));
        assert_eq!((query.as_str(), selected), ("", 0));
    }

    #[gpui::test]
    async fn a_readable_capture_gets_a_thumbnail_and_a_stale_one_is_dropped(
        cx: &mut gpui::TestAppContext,
    ) {
        let documents = tempfile::tempdir().unwrap();
        let (mut cx, view, root) = open(cx, documents.path());
        // A real image beside a file that only has the extension of one: the
        // first ends up with a thumbnail, the second keeps the gradient.
        let shot = root.join("shot.png");
        image::RgbImage::new(320, 240)
            .save_with_format(&shot, image::ImageFormat::Png)
            .unwrap();
        write(&root, "broken.png");

        view.update(&mut cx, |view, cx| view.reload(cx));
        cx.run_until_parked();

        let thumbs: Vec<Option<PathBuf>> = view.read_with(&cx, |view, _| {
            view.captures
                .iter()
                .map(|capture| capture.thumb.as_ref().map(|thumb| thumb.image.clone()))
                .collect()
        });
        let made: Vec<&PathBuf> = thumbs.iter().flatten().collect();
        assert_eq!(made.len(), 1, "only the readable one, {thumbs:?}");
        assert!(made[0].is_file(), "the tile points at a file that exists");

        // A thumbnail from a listing that has already been replaced belongs to
        // nothing. It has to be dropped, not hung on whichever tile now sits
        // where its own used to.
        let stale = Thumb {
            image: made[0].clone(),
            duration: None,
        };
        view.update(&mut cx, |view, cx| {
            let generation = view.generation;
            view.captures[0].thumb = None;
            view.fill(generation.wrapping_sub(1), &shot, stale, cx);
        });
        assert!(
            view.read_with(&cx, |view, _| view.captures[0].thumb.is_none()),
            "a thumbnail from the previous listing"
        );
    }

    #[gpui::test]
    fn an_empty_folder_paints_the_empty_state(cx: &mut gpui::TestAppContext) {
        let documents = tempfile::tempdir().unwrap();
        let (mut cx, view, _root) = open(cx, documents.path());

        // Before the listing lands the screen must not claim the folder is
        // empty, because it has not looked yet.
        assert!(!view.read_with(&cx, |view, _| view.loaded));
        view.update(&mut cx, |view, cx| view.reload(cx));
        cx.run_until_parked();
        assert!(view.read_with(&cx, |view, _| view.loaded));
        assert!(view.read_with(&cx, |view, _| view.captures.is_empty()));
    }

    #[gpui::test]
    fn a_deleted_tile_fades_before_it_goes(cx: &mut gpui::TestAppContext) {
        let documents = tempfile::tempdir().unwrap();
        let (mut cx, view, root) = open(cx, documents.path());
        for name in ["a.png", "b.png"] {
            write(&root, name);
        }
        view.update(&mut cx, |view, cx| view.reload(cx));
        cx.run_until_parked();

        // `leave` is what `delete` does once the Recycle Bin has the file;
        // called directly so the test does not fill the real one.
        let gone = view.read_with(&cx, |view, _| view.captures[0].path.clone());
        view.update(&mut cx, |view, cx| {
            view.hover(0, true, cx);
            view.leave(gone.clone(), cx);
        });
        cx.run_until_parked();
        let (count, leaving, hovered) = view.read_with(&cx, |view, _| {
            (
                view.captures.len(),
                view.leaving.contains(&gone),
                view.hovered,
            )
        });
        assert_eq!(count, 2, "still drawn while it fades");
        assert!(leaving);
        assert_eq!(hovered, None, "no actions on a leaving tile");

        // A delete that races the fade is ignored, not repeated.
        view.update(&mut cx, |view, cx| view.delete(vec![gone.clone()], cx));
        assert!(gone.is_file(), "no second trip to the Recycle Bin");

        cx.executor().advance_clock(crate::motion::TILE_LEAVE);
        cx.run_until_parked();
        let (paths, unmarked) = view.read_with(&cx, |view, _| {
            let paths: Vec<PathBuf> = view.captures.iter().map(|c| c.path.clone()).collect();
            (paths, view.leaving.is_empty())
        });
        assert_eq!(paths.len(), 1);
        assert!(!paths.contains(&gone));
        assert!(unmarked, "nothing left marked");

        // A listing that still sees the file while its tile is leaving must
        // not bring that tile back.
        let other = paths[0].clone();
        view.update(&mut cx, |view, cx| {
            view.leave(other.clone(), cx);
            view.reload(cx);
        });
        cx.run_until_parked();
        assert!(
            view.read_with(&cx, |view, _| view.captures.iter().all(|c| c.path != other)),
            "a re-listing mid-fade"
        );
        cx.executor().advance_clock(crate::motion::TILE_LEAVE);
        cx.run_until_parked();
        assert!(view.read_with(&cx, |view, _| view.leaving.is_empty()));
    }

    #[test]
    fn a_tile_is_its_thumbnail_and_its_two_lines() {
        // Fixed height, so the parts must add up: a tile shorter than them
        // clips the timestamp.
        let meta = META_PY + NAME_LINE + META_GAP + WHEN_LINE + META_PY;
        assert_eq!(THUMB_H + meta, TILE_H, "thumbnail and meta");
    }

    #[test]
    fn the_window_matches_the_mac_and_shows_two_full_rows() {
        // 540 x 460 like the Mac. The grid scrolls, so the third row may be
        // cut; two full rows under the filter row must still fit.
        assert_eq!(theme::GALLERY_H, 460.0);
        let rows = 2.0 * TILE_H + GRID_GAP;
        let s = theme::SPACE_12;
        let body = s + HEADER_H + theme::SPACE_8 + rows + s;
        assert!(theme::TITLEBAR_H + body <= theme::GALLERY_H);
        let width = theme::GALLERY_W - 2.0 * s - 2.0 * GRID_GAP;
        assert!(
            (width / COLUMNS as f32 - 165.0).abs() < 1.0,
            "tile ~165 wide"
        );
    }

    #[test]
    fn images_covers_both_extensions_the_pipeline_writes() {
        assert!(Filter::Images.accepts(Kind::Png));
        assert!(Filter::Images.accepts(Kind::Jpg));
        assert!(!Filter::Images.accepts(Kind::Gif), "GIF has its own chip");
        assert!(!Filter::Video.accepts(Kind::Gif), "and it is not video");
        for kind in [Kind::Png, Kind::Jpg, Kind::Mp4, Kind::Gif] {
            assert!(Filter::All.accepts(kind));
        }
    }

    #[test]
    fn the_day_boundary_is_a_calendar_day_not_a_duration() {
        let now = Local.with_ymd_and_hms(2026, 8, 27, 12, 0, 0).unwrap();
        let ago = |hours: i64, minutes: i64| {
            SystemTime::from(
                now - chrono::Duration::hours(hours) - chrono::Duration::minutes(minutes),
            )
        };
        assert_eq!(when_label(ago(0, 0), now), "Just now");
        assert_eq!(when_label(ago(0, 18), now), "18 min ago");
        assert_eq!(when_label(ago(3, 0), now), "3 h ago");
        // Last night, and a person calls it yesterday. An elapsed-hours rule
        // would have said "13 h ago" here and "36 h ago" on the line below.
        assert_eq!(when_label(ago(13, 0), now), "Yesterday");
        assert_eq!(when_label(ago(36, 0), now), "Yesterday");
        assert_eq!(when_label(ago(60, 0), now), "25 Aug");
    }

    #[test]
    fn minutes_still_read_as_minutes_across_midnight() {
        // Ten past midnight, looking at a capture from a quarter to. The
        // calendar says yesterday and the clock says twenty-five minutes; the
        // clock is the one that answers "when was this".
        let now = Local.with_ymd_and_hms(2026, 8, 27, 0, 10, 0).unwrap();
        let quarter_to = SystemTime::from(now - chrono::Duration::minutes(25));
        assert_eq!(when_label(quarter_to, now), "25 min ago");
    }

    #[test]
    fn an_older_year_says_which_year() {
        let now = Local.with_ymd_and_hms(2026, 1, 4, 12, 0, 0).unwrap();
        let then = SystemTime::from(Local.with_ymd_and_hms(2025, 12, 26, 9, 0, 0).unwrap());
        assert_eq!(when_label(then, now), "26 Dec 2025");
    }

    #[test]
    fn a_clock_that_ran_backwards_does_not_print_a_negative_age() {
        let now = Local.with_ymd_and_hms(2026, 8, 27, 12, 0, 0).unwrap();
        let ahead = SystemTime::from(now + chrono::Duration::hours(3));
        assert_eq!(when_label(ahead, now), "Just now");
    }
}
