//! Settings, laid out as the Mac's `SettingsView`: quality presets first,
//! then Capture, Shortcuts, the encoder knobs folded under Advanced, and the
//! capture folder. One column that scrolls, rather than tabs.
//!
//! Every row here writes a key that something reads.
//!
//! The `Change` beside the capture folder is an `Open` instead: `capture_root`
//! lives on `AppPaths`, which is discovered at startup rather than saved, so
//! there is nothing a folder picker could write to.

use gpui::{
    Anchor, Context, Entity, FocusHandle, FontWeight, IntoElement, ParentElement as _, Render,
    Role, ScrollHandle, SharedString, Styled as _, Window, anchored, deferred, div, prelude::*, px,
};
use rapidcap_capture::{CaptureCommand, ScreenshotAfter, Settings};

use crate::controller::AppController;
use crate::gallery::home_relative;
use crate::i18n::t;
use crate::icons::Icon;
use crate::platform::{
    UNBOUND, chord_from_keystroke, chord_string, command_key, conflicting_command,
    default_hotkey_specs, hotkey_specs, open_path, print_screen_chord, rebind_hotkey,
    reset_hotkeys, snipping_tool_holds,
};
use crate::window::{
    SelectConfirmAction, SelectFirstAction, SelectLastAction, SelectNextAction, SelectPrevAction,
};
use crate::{controls, menu, theme};
use global_hotkey::hotkey::{Code, Modifiers};

/// Frame rates offered for a video recording.
///
/// Three, not a free number: 24 is what film looks like, 30 is the default and
/// what a screen recording is normally shared at, and 60 is for anything with
/// motion in it. Everything between them is a file-size decision nobody makes
/// deliberately.
const VIDEO_FPS: [u32; 3] = [24, 30, 60];

/// GIF frame rates. Lower than video on purpose - a GIF pays for every frame
/// twice, once in palette and once in size.
const GIF_FPS: [u32; 3] = [10, 15, 20];

const AUDIO_BITRATE: [u32; 3] = [96_000, 128_000, 192_000];

/// Where a PNG screenshot stops being worth keeping lossless.
///
/// There is no `off` here because there is no key for one: the threshold is a
/// `usize` compared against the encoded length, so switching conversion off
/// would mean writing `usize::MAX` into the settings file and calling that a
/// setting. Four real sizes instead.
const JPEG_THRESHOLD: [usize; 4] = [1 << 20, 2 << 20, 4 << 20, 8 << 20];

/// A video quality tier: one name over the three keys that actually change.
///
/// The design system shows `High` with `3 Mbps · NVENC preset p7, tune hq`
/// underneath it, which is the whole reason this is one row rather than three -
/// nobody picks a preset string, they pick how good it should look.
struct Quality {
    name: &'static str,
    bitrate: u32,
    preset: &'static str,
    tune: &'static str,
}

const QUALITY: [Quality; 3] = [
    Quality {
        name: "Standard",
        bitrate: 1_500_000,
        preset: "p5",
        tune: "hq",
    },
    Quality {
        name: "High",
        bitrate: 3_000_000,
        preset: "p7",
        tune: "hq",
    },
    Quality {
        name: "Maximum",
        bitrate: 6_000_000,
        preset: "p7",
        tune: "hq",
    },
];

/// The countdown delays, the same segmented track as the panel's.
const COUNTDOWN: [u8; 4] = AppController::COUNTDOWN_CHOICES;

/// The dithers, in FFmpeg's spelling, with what to call each one and what it
/// costs. The order is the one `DITHERS` validates against, so a file the
/// loader accepts is always a choice this select can tick.
///
/// The line is short on purpose. It shares the row with a select pill, at
/// 11px, in 400px of window: anything past about thirty characters wrapped
/// onto a second line the row has no height for. It also leaves the name out -
/// the pill beside it already says which dither is set.
const GIF_DITHER: [(&str, &str, &str); 6] = [
    (
        "sierra2_4a",
        "Sierra 2-4A",
        "Smooth gradients at 256 colours",
    ),
    ("sierra2", "Sierra 2", "Wider kernel, a little softer"),
    (
        "floyd_steinberg",
        "Floyd-Steinberg",
        "Classic kernel, a bit grainier",
    ),
    ("heckbert", "Heckbert", "Smallest kernel, coarser grain"),
    ("bayer", "Bayer", "Fixed pattern, smaller files"),
    ("none", "None", "No dithering, gradients band"),
];

/// GIF palette statistics, in FFmpeg's spelling, in the order
/// `PALETTE_STATS_MODES` validates against.
const GIF_PALETTE: [(&str, &str); 3] = [
    ("full", "Whole clip"),
    ("diff", "Changes only"),
    ("single", "Per frame"),
];

/// What happens once a screenshot is saved, in the Mac's order.
const SCREENSHOT_AFTER: [(ScreenshotAfter, &str); 3] = [
    (ScreenshotAfter::Copy, "Copy"),
    (ScreenshotAfter::OpenEditor, "Open editor"),
    (ScreenshotAfter::CopyAndEdit, "Copy and edit"),
];

/// Delay before a screenshot is taken, in seconds; 0 is instant.
const SCREENSHOT_DELAY: [u8; 4] = [0, 3, 5, 10];

/// Every select on the screen.
///
/// One enum rather than five little widgets, because the difference between
/// them is a table of values and a line that writes it - everything else,
/// including the whole keyboard route through the menu, is identical.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Select {
    VideoFps,
    Quality,
    GifFps,
    GifDither,
    GifPalette,
    AudioBitrate,
    JpegThreshold,
    ScreenshotAfter,
    ScreenshotDelay,
}

impl Select {
    const fn id(self) -> &'static str {
        match self {
            Self::VideoFps => "settings-video-fps",
            Self::Quality => "settings-quality",
            Self::GifFps => "settings-gif-fps",
            Self::GifDither => "settings-gif-dither",
            Self::GifPalette => "settings-gif-palette",
            Self::AudioBitrate => "settings-audio-bitrate",
            Self::JpegThreshold => "settings-jpeg-threshold",
            Self::ScreenshotAfter => "settings-screenshot-after",
            Self::ScreenshotDelay => "settings-screenshot-delay",
        }
    }

    /// The row the pill sits in. Same reason as [`Self::menu_id`]: the row is
    /// the pill's parent, not its sibling, but an id repeated down a branch is
    /// still one path in the dispatch tree.
    const fn row_id(self) -> &'static str {
        match self {
            Self::VideoFps => "settings-video-fps-row",
            Self::Quality => "settings-quality-row",
            Self::GifFps => "settings-gif-fps-row",
            Self::GifDither => "settings-gif-dither-row",
            Self::GifPalette => "settings-gif-palette-row",
            Self::AudioBitrate => "settings-audio-bitrate-row",
            Self::JpegThreshold => "settings-jpeg-threshold-row",
            Self::ScreenshotAfter => "settings-screenshot-after-row",
            Self::ScreenshotDelay => "settings-screenshot-delay-row",
        }
    }

    /// The menu's own id. The pill and the menu are siblings under the same
    /// parent, and two siblings sharing an `ElementId` is one hit-test target
    /// for both of them.
    const fn menu_id(self) -> &'static str {
        match self {
            Self::VideoFps => "settings-video-fps-menu",
            Self::Quality => "settings-quality-menu",
            Self::GifFps => "settings-gif-fps-menu",
            Self::GifDither => "settings-gif-dither-menu",
            Self::GifPalette => "settings-gif-palette-menu",
            Self::AudioBitrate => "settings-audio-bitrate-menu",
            Self::JpegThreshold => "settings-jpeg-threshold-menu",
            Self::ScreenshotAfter => "settings-screenshot-after-menu",
            Self::ScreenshotDelay => "settings-screenshot-delay-menu",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::VideoFps => t("Video frame rate"),
            Self::Quality => t("Video quality"),
            Self::GifFps => t("GIF frame rate"),
            Self::GifDither => t("Dithering"),
            Self::GifPalette => t("Palette"),
            Self::AudioBitrate => t("Audio bitrate"),
            Self::JpegThreshold => t("Save as JPEG above"),
            Self::ScreenshotAfter => t("After a screenshot"),
            Self::ScreenshotDelay => t("Screenshot delay"),
        }
    }

    /// What the row itself reads. The section label above the card already
    /// says Video, GIF or Audio, so the row does not say it again; the full
    /// [`Self::label`] stays the accessible name, where there is no heading
    /// beside it to lean on.
    fn row_label(self) -> &'static str {
        match self {
            Self::VideoFps | Self::GifFps => t("Frame rate"),
            Self::Quality => t("Quality"),
            Self::AudioBitrate => t("Bitrate"),
            Self::GifDither
            | Self::GifPalette
            | Self::JpegThreshold
            | Self::ScreenshotAfter
            | Self::ScreenshotDelay => self.label(),
        }
    }

    /// How many choices this select offers.
    fn len(self) -> usize {
        match self {
            Self::VideoFps => VIDEO_FPS.len(),
            Self::Quality => QUALITY.len(),
            Self::GifFps => GIF_FPS.len(),
            Self::GifDither => GIF_DITHER.len(),
            Self::GifPalette => GIF_PALETTE.len(),
            Self::AudioBitrate => AUDIO_BITRATE.len(),
            Self::JpegThreshold => JPEG_THRESHOLD.len(),
            Self::ScreenshotAfter => SCREENSHOT_AFTER.len(),
            Self::ScreenshotDelay => SCREENSHOT_DELAY.len(),
        }
    }

    /// Which choice is currently set, or `None` when the settings file holds a
    /// value that is not on the list. Hand-edited files do that, and a select
    /// that ticks nothing is the honest way to show it.
    fn current(self, settings: &Settings) -> Option<usize> {
        match self {
            Self::VideoFps => VIDEO_FPS.iter().position(|fps| *fps == settings.video.fps),
            Self::Quality => QUALITY
                .iter()
                .position(|quality| quality.bitrate == settings.video.bitrate),
            Self::GifFps => GIF_FPS.iter().position(|fps| *fps == settings.gif.fps),
            Self::GifDither => GIF_DITHER
                .iter()
                .position(|(name, ..)| *name == settings.gif.dither),
            Self::GifPalette => GIF_PALETTE
                .iter()
                .position(|(name, _)| *name == settings.gif.palette_stats_mode),
            Self::AudioBitrate => AUDIO_BITRATE
                .iter()
                .position(|rate| *rate == settings.audio.bitrate),
            Self::JpegThreshold => JPEG_THRESHOLD
                .iter()
                .position(|bytes| *bytes == settings.screenshot.png_to_jpeg_threshold_bytes),
            Self::ScreenshotAfter => SCREENSHOT_AFTER
                .iter()
                .position(|(after, _)| *after == settings.screenshot.after),
            Self::ScreenshotDelay => SCREENSHOT_DELAY
                .iter()
                .position(|seconds| *seconds == settings.screenshot.countdown_seconds),
        }
    }

    /// What one choice is called.
    fn name(self, index: usize) -> SharedString {
        match self {
            Self::VideoFps => format!("{} FPS", VIDEO_FPS[index]).into(),
            Self::Quality => t(QUALITY[index].name).into(),
            Self::GifFps => format!("{} FPS", GIF_FPS[index]).into(),
            Self::GifDither => t(GIF_DITHER[index].1).into(),
            Self::GifPalette => t(GIF_PALETTE[index].1).into(),
            Self::AudioBitrate => format!("{} kbps", AUDIO_BITRATE[index] / 1_000).into(),
            Self::JpegThreshold => megabytes(JPEG_THRESHOLD[index]).into(),
            Self::ScreenshotAfter => t(SCREENSHOT_AFTER[index].1).into(),
            Self::ScreenshotDelay => delay_name(SCREENSHOT_DELAY[index]).into(),
        }
    }

    /// The right-hand column: what the choice costs, never what it is called
    /// again. Only quality has one, because a preset string is the only thing
    /// on this screen a name genuinely hides.
    fn detail(self, index: usize) -> Option<SharedString> {
        match self {
            Self::Quality => {
                let quality = &QUALITY[index];
                Some(
                    format!(
                        "{} Mbps · {} {}",
                        quality.bitrate / 1_000_000,
                        quality.preset,
                        quality.tune
                    )
                    .into(),
                )
            }
            _ => None,
        }
    }

    /// The second line under the label, which makes the row tall.
    ///
    /// Dithering explains the choice that is set; the rest say what the
    /// setting is for, as the Mac rows do. A number in a unit the label
    /// already names needs no second line.
    ///
    /// Nothing when the file holds a name that is not on the list: there is no
    /// blurb to show for a value this screen does not know.
    fn sub(self, settings: &Settings) -> Option<SharedString> {
        match self {
            Self::GifDither => self.current(settings).map(|index| {
                let (_, _, blurb) = GIF_DITHER[index];
                t(blurb).into()
            }),
            Self::GifPalette => Some(t("One for the clip, or one per frame").into()),
            Self::AudioBitrate => Some(t("System audio in videos").into()),
            Self::JpegThreshold => Some(t("Large PNGs become JPEG").into()),
            Self::ScreenshotDelay => Some(t("Countdown before the shot").into()),
            _ => None,
        }
    }

    /// What the closed pill reads.
    fn value(self, settings: &Settings) -> SharedString {
        match self.current(settings) {
            Some(index) => self.name(index),
            // Whatever is in the file, shown as-is. A select that silently
            // rounded to the nearest offered value would rewrite a deliberate
            // hand edit the first time the screen was opened.
            None => match self {
                Self::VideoFps => format!("{} FPS", settings.video.fps).into(),
                Self::Quality => format!("{} Mbps", settings.video.bitrate / 1_000_000).into(),
                Self::GifFps => format!("{} FPS", settings.gif.fps).into(),
                Self::GifDither => settings.gif.dither.clone().into(),
                Self::GifPalette => settings.gif.palette_stats_mode.clone().into(),
                Self::AudioBitrate => format!("{} kbps", settings.audio.bitrate / 1_000).into(),
                Self::JpegThreshold => {
                    megabytes(settings.screenshot.png_to_jpeg_threshold_bytes).into()
                }
                // Every variant is on the list, so this arm never runs.
                Self::ScreenshotAfter => t("Copy").into(),
                Self::ScreenshotDelay => delay_name(settings.screenshot.countdown_seconds).into(),
            },
        }
    }

    fn entries(self, settings: &Settings) -> Vec<menu::Entry> {
        let current = self.current(settings);
        (0..self.len())
            .map(|index| {
                let mut item = menu::Item::new(format!("{}-{index}", self.id()), self.name(index))
                    .selected(current == Some(index));
                if let Some(detail) = self.detail(index) {
                    item = item.detail(detail);
                }
                menu::Entry::Item(item)
            })
            .collect()
    }

    /// Write the choice. Quality moves three keys at once, which is the whole
    /// reason it is a tier and not a bitrate field.
    fn choose(self, index: usize, settings: &mut Settings) {
        match self {
            Self::VideoFps => settings.video.fps = VIDEO_FPS[index],
            Self::Quality => {
                let quality = &QUALITY[index];
                settings.video.bitrate = quality.bitrate;
                settings.video.preset = quality.preset.to_string();
                settings.video.tune = quality.tune.to_string();
            }
            Self::GifFps => settings.gif.fps = GIF_FPS[index],
            Self::GifDither => settings.gif.dither = GIF_DITHER[index].0.to_string(),
            Self::GifPalette => settings.gif.palette_stats_mode = GIF_PALETTE[index].0.to_string(),
            Self::AudioBitrate => settings.audio.bitrate = AUDIO_BITRATE[index],
            Self::JpegThreshold => {
                settings.screenshot.png_to_jpeg_threshold_bytes = JPEG_THRESHOLD[index]
            }
            Self::ScreenshotAfter => settings.screenshot.after = SCREENSHOT_AFTER[index].0,
            Self::ScreenshotDelay => {
                settings.screenshot.countdown_seconds = SCREENSHOT_DELAY[index]
            }
        }
    }
}

/// "Off" or "5 s".
fn delay_name(seconds: u8) -> String {
    if seconds == 0 {
        t("Off").to_string()
    } else {
        format!("{seconds} s")
    }
}

/// A byte count as whole megabytes. Every threshold offered is one, so there is
/// no fractional case to get wrong.
fn megabytes(bytes: usize) -> String {
    format!("{} MB", bytes / (1 << 20))
}

/// A whole-app quality profile: one press sets every knob Advanced exposes.
/// Detected back from the values, so a hand-tuned file shows as Custom. The
/// values are the Mac's (`SettingsView.swift`), so both apps agree on which
/// preset a settings file is.
struct Preset {
    id: &'static str,
    name: &'static str,
    tagline: &'static str,
    icon: Icon,
    apply: fn(&mut Settings),
}

impl Preset {
    fn matches(&self, settings: &Settings) -> bool {
        let mut copy = settings.clone();
        (self.apply)(&mut copy);
        copy == *settings
    }
}

const PRESETS: [Preset; 3] = [
    Preset {
        id: "settings-preset-studio",
        name: "Studio",
        tagline: "Sharpest frames, smoothest motion",
        icon: Icon::PresetStudio,
        apply: |s| {
            s.video.fps = 60;
            s.video.bitrate = 6_000_000;
            s.video.preset = "p7".into();
            s.video.tune = "hq".into();
            s.gif.fps = 20;
            s.gif.dither = "sierra2_4a".into();
            s.gif.palette_stats_mode = "full".into();
            s.audio.bitrate = 192_000;
            s.screenshot.png_to_jpeg_threshold_bytes = 8 << 20;
        },
    },
    Preset {
        id: "settings-preset-everyday",
        name: "Everyday",
        tagline: "Crisp enough, light enough",
        icon: Icon::PresetEveryday,
        apply: |s| {
            s.video.fps = 30;
            s.video.bitrate = 3_000_000;
            s.video.preset = "p7".into();
            s.video.tune = "hq".into();
            s.gif.fps = 15;
            s.gif.dither = "sierra2_4a".into();
            s.gif.palette_stats_mode = "full".into();
            s.audio.bitrate = 128_000;
            s.screenshot.png_to_jpeg_threshold_bytes = 2 << 20;
        },
    },
    Preset {
        id: "settings-preset-featherlight",
        name: "Featherlight",
        tagline: "Tiny files for chat and email",
        icon: Icon::PresetFeatherlight,
        apply: |s| {
            s.video.fps = 24;
            s.video.bitrate = 1_500_000;
            s.video.preset = "p5".into();
            s.video.tune = "hq".into();
            s.gif.fps = 10;
            s.gif.dither = "bayer".into();
            s.gif.palette_stats_mode = "diff".into();
            s.audio.bitrate = 96_000;
            s.screenshot.png_to_jpeg_threshold_bytes = 1 << 20;
        },
    },
];

pub struct SettingsView {
    controller: Entity<AppController>,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    /// The select showing its menu, and where the arrows are inside it. Only
    /// one can be open: opening a second would leave two menus over a 400px
    /// column with no room for either.
    open: Option<(Select, Option<usize>)>,
    /// Whether Reset has been pressed once already.
    ///
    /// Reset throws away every setting on the screen and there is no undo, so
    /// it asks twice. A modal for one button is furniture; the button changing
    /// its own label is the same question with none of the machinery.
    confirm_reset: bool,
    /// Whether the Advanced disclosure is open. Shut by default, as on the
    /// Mac: the presets cover what most people change.
    advanced: bool,
    _controller: gpui::Subscription,
    /// The command whose row is waiting for a chord.
    recording: Option<CaptureCommand>,
    /// A short line shown under one row: a chord another command holds.
    notice: Option<(CaptureCommand, SharedString)>,
    _notice_timer: Option<gpui::Task<()>>,
    _keys: gpui::Subscription,
}

impl SettingsView {
    pub fn new(cx: &mut Context<Self>, controller: Entity<AppController>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            open: None,
            confirm_reset: false,
            advanced: false,
            // Settings can move without this screen touching them - the panel
            // owns the countdown and the audio chip too.
            _controller: cx.observe(&controller, |_, _, cx| cx.notify()),
            controller,
            recording: None,
            notice: None,
            _notice_timer: None,
            _keys: {
                // Ahead of every key binding, so Esc and the chord being
                // recorded reach the recorder instead of the panel.
                let view = cx.weak_entity();
                cx.intercept_keystrokes(move |event, window, cx| {
                    let Some(view) = view.upgrade() else {
                        return;
                    };
                    if view.read(cx).recording.is_none() {
                        return;
                    }
                    // Settings was left (Back, another screen, window hidden)
                    // or the field lost focus: stop recording, save nothing.
                    let left = !window.is_window_active()
                        || !view.read(cx).focus_handle.contains_focused(window, cx);
                    if left {
                        view.update(cx, |this, cx| this.stop_recording(cx));
                        return;
                    }
                    cx.stop_propagation();
                    view.update(cx, |this, cx| this.record_key(&event.keystroke, cx));
                })
            },
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Drop a half-recorded shortcut, so no later key press is saved.
    pub fn stop_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.take().is_some() | self.notice.take().is_some() {
            self._notice_timer = None;
            cx.notify();
        }
    }

    /// Close whatever is open. Called by Escape, which the panel handles: one
    /// press shuts the menu, the next leaves the screen.
    ///
    /// Reports whether it had anything to close, so the caller knows whether
    /// the press was already spent.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        let was_open = self.open.take().is_some() | std::mem::take(&mut self.confirm_reset);
        if was_open {
            cx.notify();
        }
        was_open
    }

    /// Shut an open menu and say whether there was one.
    ///
    /// Narrower than `dismiss`, which also disarms Reset: this is for Tab,
    /// which moves through the panel without deciding anything about the
    /// button it is moving off.
    pub fn close_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let was_open = self.open.take().is_some();
        if was_open {
            cx.notify();
        }
        was_open
    }

    fn toggle(&mut self, select: Select, cx: &mut Context<Self>) {
        // Arming Reset and then reaching for a menu is a change of mind.
        self.confirm_reset = false;
        self.open = match self.open {
            Some((open, _)) if open == select => None,
            // Opens on the row it is already set to, so the first arrow press
            // steps from the current value rather than from the top. By entry
            // rather than by choice: they line up on this screen, and would
            // stop lining up the day one of these menus grew a header.
            _ => {
                let entries = select.entries(self.controller.read(cx).settings());
                Some((select, menu::selected(&entries)))
            }
        };
        cx.notify();
    }

    /// Down and Up on a select.
    ///
    /// Closed, either one opens it - that is what the pill's
    /// `aria_keyshortcuts` has been promising, and what every combo box on
    /// both platforms does. Open, they walk the rows, wrapping at both ends
    /// and stepping over anything that cannot be chosen.
    fn menu_step(&mut self, select: Select, delta: isize, cx: &mut Context<Self>) {
        let entries = select.entries(self.controller.read(cx).settings());
        let Some((open, highlighted)) = self.open.filter(|(open, _)| *open == select) else {
            self.toggle(select, cx);
            return;
        };
        self.open = Some((open, menu::step(&entries, highlighted, delta)));
        cx.notify();
    }

    /// Home and End on a select.
    ///
    /// Open, they go to the first and last row that can be chosen. Closed, they
    /// mean what they mean everywhere else in the panel, so the press is handed
    /// on: the pill's binding is the more specific of the two and is offered
    /// the key first whether or not a menu is showing, and GPUI walks the rest
    /// of the matched bindings only for a handler that propagates.
    ///
    /// `step` from nothing already lands on the first row going forward and the
    /// last going back, which is the whole of what these two need.
    fn menu_edge(&mut self, select: Select, delta: isize, cx: &mut Context<Self>) {
        let Some((open, _)) = self.open.filter(|(open, _)| *open == select) else {
            cx.propagate();
            return;
        };
        let entries = select.entries(self.controller.read(cx).settings());
        self.open = Some((open, menu::step(&entries, None, delta)));
        cx.notify();
    }

    /// Enter and Space on a select.
    ///
    /// Closed, they open it. Open on a row, they take that row. Open on
    /// nothing - which only an empty menu can be - they shut it, because there
    /// is nothing there to take.
    fn menu_confirm(&mut self, select: Select, cx: &mut Context<Self>) {
        match self.open {
            Some((open, Some(index))) if open == select => self.choose(select, index, cx),
            Some((open, None)) if open == select => {
                self.open = None;
                cx.notify();
            }
            _ => self.toggle(select, cx),
        }
    }

    fn choose(&mut self, select: Select, index: usize, cx: &mut Context<Self>) {
        self.open = None;
        self.controller.update(cx, |controller, cx| {
            controller.edit_settings(|settings| select.choose(index, settings), cx);
        });
        cx.notify();
    }

    /// A titled card: the heading outside, 6px above the glass. Outside, not
    /// in it: a heading inside a card is a row that cannot be used.
    fn section(&self, label: &str, rows: Vec<gpui::AnyElement>) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap(theme::u(theme::GAP_CHIP))
            .child(controls::section_title(label))
            .child(controls::card().children(divided(rows)))
    }

    /// A select row: the pill, and the menu hanging under it when it is open.
    ///
    /// The menu is `deferred` so it paints over the rows below rather than
    /// under them. `anchored` with no position of its own opens where it is
    /// laid out, so it sits in a zero-size box pinned to the pill's top-right
    /// corner and hangs from its own top-right: right edges line up and the
    /// menu opens directly below the pill.
    fn select_row(&self, select: Select, cx: &mut Context<Self>) -> gpui::AnyElement {
        let settings = self.controller.read(cx).settings().clone();
        let open = match self.open {
            Some((open, highlighted)) if open == select => Some(highlighted),
            _ => None,
        };
        let entries = select.entries(&settings);
        controls::row(select.row_id(), select.row_label(), select.sub(&settings))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .child(
                        controls::select(
                            select.id(),
                            select.label(),
                            select.value(&settings),
                            open.is_some(),
                        )
                        .on_action(cx.listener(move |this, _: &SelectNextAction, _, cx| {
                            this.menu_step(select, 1, cx)
                        }))
                        .on_action(cx.listener(move |this, _: &SelectPrevAction, _, cx| {
                            this.menu_step(select, -1, cx)
                        }))
                        .on_action(cx.listener(move |this, _: &SelectFirstAction, _, cx| {
                            this.menu_edge(select, 1, cx)
                        }))
                        .on_action(cx.listener(move |this, _: &SelectLastAction, _, cx| {
                            this.menu_edge(select, -1, cx)
                        }))
                        .on_action(cx.listener(move |this, _: &SelectConfirmAction, _, cx| {
                            this.menu_confirm(select, cx)
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle(select, cx))),
                    )
                    .children(open.map(|highlighted| {
                        div().absolute().top_0().right_0().size_0().child(deferred(
                            anchored()
                                .anchor(Anchor::TopRight)
                                // Clear of the 22px pill it belongs to, by the
                                // same 4px the menu keeps inside its own border.
                                .offset(gpui::point(px(0.0), px(26.0)))
                                .snap_to_window_with_margin(px(8.0))
                                .child(
                                    menu::surface(select.menu_id(), menu::WIDTH)
                                        // A click anywhere else shuts it, which is
                                        // the half of a menu that Escape does not
                                        // cover: the pointer is already somewhere
                                        // other than the menu by the time anyone
                                        // notices it is still open.
                                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                            this.open = None;
                                            cx.notify();
                                        }))
                                        .children(entries.iter().enumerate().map(
                                            |(index, entry)| {
                                                let row =
                                                    menu::entry(entry, highlighted == Some(index));
                                                div()
                                                    .id(("menu-row", index))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.choose(select, index, cx)
                                                    }))
                                                    .child(row)
                                            },
                                        )),
                                ),
                        ))
                    })),
            )
            .into_any_element()
    }

    /// Reset, which asks twice.
    ///
    /// The second press is the destructive one, so that is the press that turns
    /// the button red - a control that is already red before it does anything
    /// irreversible is a colour, not a warning.
    fn reset_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let armed = self.confirm_reset;
        controls::action_button(
            "settings-reset-button",
            if armed {
                t("Confirm reset")
            } else {
                t("Reset")
            },
            armed,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            if !armed {
                this.confirm_reset = true;
                cx.notify();
                return;
            }
            this.confirm_reset = false;
            this.controller.update(cx, |controller, cx| {
                controller.edit_settings(|settings| *settings = Settings::default(), cx);
            });
            // The saved rebinds are gone; the live ones go with them.
            let unavailable = reset_hotkeys(cx);
            this.controller.update(cx, |controller, cx| {
                controller.set_unavailable_hotkeys(unavailable, cx)
            });
            cx.notify();
        }))
    }

    /// The five chords, which of them the OS refused, and the recorder.
    ///
    /// `RegisterHotKey` is first-come-first-served, so a chord another running
    /// app claimed first simply fails for RapidCap. The row says so, and a
    /// click on the chord records a new one.
    fn hotkey_rows(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let controller = self.controller.read(cx);
        let rows: Vec<_> = hotkey_specs()
            .into_iter()
            .map(|spec| {
                let command = spec.command();
                let default_unbound = default_hotkey_specs()
                    .into_iter()
                    .any(|default| default.command() == command && default.chord().is_none());
                let registered = controller.hotkey_registered(command);
                let snipping = !registered && spec.chord().is_some_and(snipping_tool_holds);
                (
                    command,
                    spec.label(),
                    default_unbound,
                    !registered,
                    snipping,
                )
            })
            .collect();
        rows.into_iter()
            .map(|(command, label, default_unbound, clash, snipping)| {
                let recording = self.recording == Some(command);
                let sub = match &self.notice {
                    Some((noticed, text)) if *noticed == command => Some(text.clone()),
                    _ if recording && default_unbound => {
                        Some(t("Esc cancels · Backspace clears the shortcut").into())
                    }
                    _ if recording => {
                        Some(t("Esc cancels · Backspace restores the default").into())
                    }
                    _ if clash && snipping => Some(t("Used by Snipping Tool").into()),
                    _ if clash => Some(t("In use by another app").into()),
                    _ if label.is_none() => Some(t("Click to set").into()),
                    _ => Some(command_description(command).into()),
                };
                let label = label.unwrap_or_else(|| t("Not set").into());
                // GPUI never sees a Print Screen key-down, so the recorder
                // offers it as a button, with whatever modifiers are held.
                let print_screen = recording.then(|| {
                    controls::action_button("hotkey-print-screen", t("Print Screen"), false)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let chord = print_screen_chord(&window.modifiers());
                            this.assign(command, Some(chord), cx);
                        }))
                });
                let snipping_link = (clash && !recording && snipping).then(|| {
                    controls::action_button(
                        "hotkey-snipping-setting",
                        t("Open Windows setting"),
                        false,
                    )
                    .on_click(|_, _, _| {
                        let uri = std::path::Path::new("ms-settings:easeofaccess-keyboard");
                        if let Err(error) = open_path(uri) {
                            tracing::warn!(%error, "open keyboard settings");
                        }
                    })
                });
                controls::row(command_id(command), command_name(command), sub)
                    .children(snipping_link)
                    .children(print_screen)
                    .child(
                        controls::shortcut_field(field_id(command), label, clash, recording)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.recording = if this.recording == Some(command) {
                                    None
                                } else {
                                    Some(command)
                                };
                                this.notice = None;
                                this.focus_handle.focus(window, cx);
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// One key press while a row is recording. Esc stops, Backspace or Delete
    /// puts the default back, anything that makes a chord is assigned, and
    /// anything else - a bare letter - keeps listening.
    fn record_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) {
        let Some(command) = self.recording else {
            return;
        };
        let bare = !keystroke.modifiers.modified();
        match keystroke.key.as_str() {
            "escape" if bare => {
                self.recording = None;
                cx.notify();
                return;
            }
            "backspace" | "delete" if bare => {
                // The default: a chord, or none for commands that ship unbound.
                let default = default_hotkey_specs()
                    .into_iter()
                    .find(|spec| spec.command() == command)
                    .and_then(|spec| spec.chord());
                self.assign(command, default, cx);
                return;
            }
            _ => {}
        }
        if let Some(chord) = chord_from_keystroke(keystroke) {
            self.assign(command, Some(chord), cx);
        }
    }

    /// Put `command` on a chord, or unbind it with `None`: refused if another
    /// RapidCap command holds the chord, otherwise registered now and saved.
    /// A chord the OS refuses is kept and the row turns amber.
    fn assign(
        &mut self,
        command: CaptureCommand,
        chord: Option<(Modifiers, Code)>,
        cx: &mut Context<Self>,
    ) {
        self.recording = None;
        if let Some(other) = chord.and_then(|(modifiers, code)| {
            conflicting_command(&hotkey_specs(), command, modifiers, code)
        }) {
            let text = t("Already used by {command}").replace("{command}", command_name(other));
            self.flash(command, text.into(), cx);
            return;
        }
        let (_, unavailable) = rebind_hotkey(cx, command, chord);
        let is_default = default_hotkey_specs()
            .into_iter()
            .any(|spec| spec.command() == command && spec.chord() == chord);
        let key = command_key(command);
        let saved = chord.map_or_else(
            || UNBOUND.to_string(),
            |(modifiers, code)| chord_string(modifiers, code),
        );
        self.controller.update(cx, |controller, cx| {
            controller.set_unavailable_hotkeys(unavailable, cx);
            controller.edit_settings(
                |settings| {
                    if is_default {
                        settings.shortcuts.remove(key);
                    } else {
                        settings.shortcuts.insert(key.to_string(), saved);
                    }
                },
                cx,
            );
        });
        cx.notify();
    }

    /// Show a line under one row for a few seconds.
    fn flash(&mut self, command: CaptureCommand, text: SharedString, cx: &mut Context<Self>) {
        self.notice = Some((command, text));
        self._notice_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(2500))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

const fn field_id(command: CaptureCommand) -> &'static str {
    match command {
        CaptureCommand::CaptureRegion => "hotkey-region-field",
        CaptureCommand::CaptureActiveWindow => "hotkey-window-field",
        CaptureCommand::ToggleVideo => "hotkey-video-field",
        CaptureCommand::ToggleGif => "hotkey-gif-field",
        CaptureCommand::TogglePause => "hotkey-pause-field",
        CaptureCommand::Cancel => "hotkey-cancel-field",
        CaptureCommand::CaptureDisplay => "hotkey-display-field",
        CaptureCommand::CaptureWindowUnderPointer => "hotkey-pointer-window-field",
        CaptureCommand::RepeatArea => "hotkey-repeat-area-field",
        CaptureCommand::SkipCountdown => "hotkey-skip-countdown-field",
        CaptureCommand::Restart => "hotkey-restart-field",
        CaptureCommand::Discard => "hotkey-discard-field",
        CaptureCommand::Stop => "hotkey-stop-field",
        CaptureCommand::CopyText => "hotkey-copy-text-field",
        CaptureCommand::Pin => "hotkey-pin-field",
        CaptureCommand::Measure => "hotkey-measure-field",
    }
}

/// What a command is called on the hotkeys list.
///
/// Written out here rather than reused from the mode cards: a card says
/// `Region` because an icon beside it already says what a region is, and a bare
/// row has nothing to lean on.
pub(crate) fn command_name(command: CaptureCommand) -> &'static str {
    match command {
        CaptureCommand::CaptureRegion => t("Capture region"),
        CaptureCommand::CaptureActiveWindow => t("Capture window"),
        CaptureCommand::ToggleVideo => t("Record video"),
        CaptureCommand::ToggleGif => t("Record GIF"),
        CaptureCommand::TogglePause => t("Pause · resume"),
        CaptureCommand::Cancel => t("Cancel"),
        CaptureCommand::CaptureDisplay => t("Screenshot display"),
        CaptureCommand::CaptureWindowUnderPointer => t("Window under pointer"),
        CaptureCommand::RepeatArea => t("Repeat area"),
        CaptureCommand::SkipCountdown => t("Start now"),
        CaptureCommand::Restart => t("Restart recording"),
        CaptureCommand::Discard => t("Delete recording"),
        CaptureCommand::Stop => t("Stop recording"),
        CaptureCommand::CopyText => t("Copy text"),
        CaptureCommand::Pin => t("Pin to screen"),
        CaptureCommand::Measure => t("Measure"),
    }
}

/// The one sentence under a hotkey row: what pressing the chord does.
pub(crate) fn command_description(command: CaptureCommand) -> &'static str {
    match command {
        CaptureCommand::CaptureRegion => t("Drag over the screen to capture an area."),
        CaptureCommand::CaptureActiveWindow => t("Click a window to capture it."),
        CaptureCommand::ToggleVideo => t("Start or stop a video recording."),
        CaptureCommand::ToggleGif => t("Start or stop a GIF recording."),
        CaptureCommand::TogglePause => t("Pause or resume the running recording."),
        CaptureCommand::CaptureDisplay => t("Capture the whole display under your pointer."),
        CaptureCommand::CaptureWindowUnderPointer => {
            t("Capture the window under your pointer, with no overlay.")
        }
        CaptureCommand::RepeatArea => t("Capture the last area again, with no overlay."),
        CaptureCommand::SkipCountdown => t("Skip the countdown and start recording."),
        CaptureCommand::Restart => t("Discard the take and record the same area again."),
        CaptureCommand::Stop => t("Save the recording. Cancels a countdown."),
        CaptureCommand::Discard => t("Discard the take without saving it."),
        CaptureCommand::Cancel => t("Close the capture without saving."),
        CaptureCommand::CopyText => t("Drag over text or a QR code to copy it."),
        CaptureCommand::Pin => t("Drag over an area to pin it above other windows."),
        CaptureCommand::Measure => t("Measure distances between edges on the screen."),
    }
}

const fn command_id(command: CaptureCommand) -> &'static str {
    match command {
        CaptureCommand::CaptureRegion => "hotkey-region",
        CaptureCommand::CaptureActiveWindow => "hotkey-window",
        CaptureCommand::ToggleVideo => "hotkey-video",
        CaptureCommand::ToggleGif => "hotkey-gif",
        CaptureCommand::TogglePause => "hotkey-pause",
        CaptureCommand::Cancel => "hotkey-cancel",
        CaptureCommand::CaptureDisplay => "hotkey-display",
        CaptureCommand::CaptureWindowUnderPointer => "hotkey-pointer-window",
        CaptureCommand::RepeatArea => "hotkey-repeat-area",
        CaptureCommand::SkipCountdown => "hotkey-skip-countdown",
        CaptureCommand::Restart => "hotkey-restart",
        CaptureCommand::Discard => "hotkey-discard",
        CaptureCommand::Stop => "hotkey-stop",
        CaptureCommand::CopyText => "hotkey-copy-text",
        CaptureCommand::Pin => "hotkey-pin",
        CaptureCommand::Measure => "hotkey-measure",
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = self.controller.read(cx).settings().clone();
        let paths = self.controller.read(cx).paths().clone();
        let folder = paths.capture_root.display().to_string();
        let capture_root = paths.capture_root.clone();
        // An open menu lives inside Advanced, so the disclosure cannot be shut
        // over it - the keyboard can open a select the eye cannot see.
        let advanced = self.advanced || self.open.is_some();

        div()
            .id("settings")
            .track_focus(&self.focus_handle)
            .role(Role::Group)
            .aria_label(t("Settings"))
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap(theme::u(theme::SPACE_16))
            .p(theme::u(theme::SPACE_12))
            .child(self.preset_picker(&settings, cx))
            .child(self.section(t("Capture"), self.capture_rows(&settings, cx)))
            .child(self.section(t("Shortcuts"), self.hotkey_rows(cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::u(theme::GAP_CHIP))
                    .child(
                        controls::disclosure("settings-advanced", t("Advanced"), advanced)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.advanced = !this.advanced;
                                if !this.advanced {
                                    this.open = None;
                                }
                                cx.notify();
                            })),
                    )
                    .children(advanced.then(|| self.advanced_card(cx))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::u(6.0))
                    .child(controls::section_title(t("Save to")))
                    .child(
                        controls::card().child(
                            div()
                                .id("settings-folder")
                                .aria_label(folder.clone())
                                .min_h(theme::u(theme::ROW_MIN_H))
                                .flex()
                                .items_center()
                                .gap(theme::u(10.0))
                                .child(Icon::Folder.element(theme::u(13.0), theme::accent()))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(theme::MONO)
                                        .text_size(theme::u(theme::TEXT_SECONDARY))
                                        .text_color(theme::text_primary())
                                        .child(folder_tail(&folder)),
                                )
                                .child(
                                    controls::action_button(
                                        "settings-folder-open",
                                        t("Open"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |_, _, _, _| {
                                            if let Err(error) = open_path(&capture_root) {
                                                tracing::error!(%error, "open capture folder");
                                            }
                                        },
                                    )),
                                ),
                        ),
                    ),
            )
            .child(
                // The file, named, for the settings this screen deliberately
                // does not show: the audio channel count
                // and the raw NVENC strings all live there and nowhere else.
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::u(2.0))
                    .text_size(theme::u(theme::TEXT_CAPTION))
                    .text_color(theme::text_tertiary())
                    .child(format!("RapidCap {}", env!("CARGO_PKG_VERSION")))
                    .child(div().truncate().child(home_relative(&paths.settings_file))),
            )
    }
}

impl SettingsView {
    /// The `QUALITY` heading, `Custom` when no preset matches, and the three
    /// preset cards.
    fn preset_picker(&self, settings: &Settings, cx: &mut Context<Self>) -> gpui::Div {
        let current = PRESETS.iter().position(|preset| preset.matches(settings));
        div()
            .flex()
            .flex_col()
            .gap(theme::u(theme::GAP_CHIP))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(controls::section_title(t("Quality")))
                    .children(current.is_none().then(|| {
                        div()
                            .pr(theme::u(4.0))
                            .text_size(theme::u(theme::TEXT_CAPTION))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::accent())
                            .child(t("Custom"))
                    })),
            )
            .child(
                div()
                    .flex()
                    .gap(theme::u(8.0))
                    .children(PRESETS.iter().enumerate().map(|(index, preset)| {
                        controls::preset_card(
                            preset.id,
                            preset.icon,
                            t(preset.name),
                            t(preset.tagline),
                            current == Some(index),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.controller.update(cx, |controller, cx| {
                                controller
                                    .edit_settings(|settings| (PRESETS[index].apply)(settings), cx);
                            });
                        }))
                    })),
            )
    }

    /// Countdown, Hide panel, Copy screenshots, System audio - the Mac order.
    fn capture_rows(&self, settings: &Settings, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        const SLOT_IDS: [&str; 4] = ["countdown-0", "countdown-1", "countdown-2", "countdown-3"];
        let countdown = settings.countdown_seconds;
        #[allow(unused_mut)]
        let mut rows = vec![
            controls::row(
                "settings-countdown",
                t("Countdown"),
                Some(t("Before a recording starts").into()),
            )
            .child(
                controls::segmented("settings-countdown-segmented")
                    .aria_label(t("Countdown"))
                    .children(COUNTDOWN.iter().enumerate().map(|(index, seconds)| {
                        let seconds = *seconds;
                        controls::segment(
                            SLOT_IDS[index],
                            countdown_label(seconds),
                            seconds == countdown,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.controller
                                .update(cx, |controller, cx| controller.set_countdown(seconds, cx));
                        }))
                    })),
            )
            .into_any_element(),
            controls::row(
                "settings-hide-panel",
                t("Hide panel while capturing"),
                Some(t("It never lands in a recording either way").into()),
            )
            .child(
                controls::toggle(
                    "settings-hide-panel-toggle",
                    t("Hide panel while capturing"),
                    settings.hide_panel_while_capturing,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.controller
                        .update(cx, |controller, cx| controller.toggle_hide_panel(cx));
                })),
            )
            .into_any_element(),
            controls::row(
                "settings-clipboard",
                t("Copy screenshots"),
                Some(t("Put each screenshot on the clipboard").into()),
            )
            .child(
                controls::toggle(
                    "settings-clipboard-toggle",
                    t("Copy screenshots"),
                    settings.screenshot.copy_to_clipboard,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.controller
                        .update(cx, |controller, cx| controller.toggle_copy_to_clipboard(cx));
                })),
            )
            .into_any_element(),
            controls::row(
                "settings-esc-copies",
                t("Esc copies"),
                Some(t("Esc in the preview copies the capture, then closes").into()),
            )
            .child(
                controls::toggle(
                    "settings-esc-copies-toggle",
                    t("Esc copies"),
                    settings.screenshot.copy_on_esc,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.controller
                        .update(cx, |controller, cx| controller.toggle_copy_on_esc(cx));
                })),
            )
            .into_any_element(),
            controls::row(
                "settings-audio",
                t("System audio"),
                Some(t("Record what your PC plays into videos").into()),
            )
            .child(
                controls::toggle(
                    "settings-audio-toggle",
                    t("System audio"),
                    settings.audio.enabled,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.controller
                        .update(cx, |controller, cx| controller.toggle_audio(cx));
                })),
            )
            .into_any_element(),
        ];
        #[cfg(windows)]
        rows.insert(
            3,
            controls::row(
                "settings-toast",
                t("Show notification after capture"),
                Some(t("A card in the corner with the saved file").into()),
            )
            .child(
                controls::toggle(
                    "settings-toast-toggle",
                    t("Show notification after capture"),
                    settings.show_capture_toast,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.controller.update(cx, |controller, cx| {
                        controller.edit_settings(
                            |settings| settings.show_capture_toast = !settings.show_capture_toast,
                            cx,
                        )
                    });
                })),
            )
            .into_any_element(),
        );
        #[cfg(windows)]
        rows.insert(
            4,
            controls::row(
                "settings-clicks",
                t("Show clicks"),
                Some(t("Draw a ring at each mouse click while recording.").into()),
            )
            .child(
                controls::toggle(
                    "settings-clicks-toggle",
                    t("Show clicks"),
                    settings.show_clicks,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.controller.update(cx, |controller, cx| {
                        controller.edit_settings(
                            |settings| settings.show_clicks = !settings.show_clicks,
                            cx,
                        )
                    });
                })),
            )
            .into_any_element(),
        );
        rows.push(self.select_row(Select::ScreenshotAfter, cx));
        rows.push(self.select_row(Select::ScreenshotDelay, cx));
        rows
    }

    /// The encoder knobs, grouped under subheads, and Reset at the end - the
    /// one Windows-only row, kept with the knobs it throws away.
    fn advanced_card(&self, cx: &mut Context<Self>) -> gpui::Div {
        let reset = controls::row(
            "settings-reset",
            t("Reset all settings"),
            Some(if self.confirm_reset {
                t("Press again to reset everything").into()
            } else {
                t("There is no undo").into()
            }),
        )
        .child(self.reset_button(cx))
        .into_any_element();
        controls::card()
            .child(controls::subhead(t("Video")))
            .children(divided(vec![
                self.select_row(Select::VideoFps, cx),
                self.select_row(Select::Quality, cx),
            ]))
            .child(controls::subhead(t("Audio")))
            .children(divided(vec![self.select_row(Select::AudioBitrate, cx)]))
            .child(controls::subhead("GIF"))
            .children(divided(vec![
                self.select_row(Select::GifFps, cx),
                self.select_row(Select::GifDither, cx),
                self.select_row(Select::GifPalette, cx),
            ]))
            .child(controls::subhead(t("Screenshots")))
            .children(divided(vec![
                self.select_row(Select::JpegThreshold, cx),
                reset,
            ]))
    }
}

/// Rows with a hairline between each pair and none at the ends.
fn divided(rows: Vec<gpui::AnyElement>) -> Vec<gpui::AnyElement> {
    let mut out = Vec::with_capacity(rows.len() * 2);
    for (index, row) in rows.into_iter().enumerate() {
        if index > 0 {
            out.push(controls::divider().into_any_element());
        }
        out.push(row);
    }
    out
}

/// A countdown slot. `Off` rather than `0s`, because zero seconds of waiting
/// is not a duration anybody sets; `3s` as the Mac track reads it.
fn countdown_label(seconds: u8) -> String {
    if seconds == 0 {
        t("Off").to_string()
    } else {
        format!("{seconds}s")
    }
}

/// The last two components of a path.
///
/// The head of a capture folder is the user's Documents folder on every
/// machine that will ever run this, and the tail is the part that identifies
/// it. The full string is on the field itself for anyone who needs it. Joined
/// with the platform's own separator: a backslash in a macOS path reads as a
/// Windows app that was not finished.
fn folder_tail(path: &str) -> String {
    let separator = |c: char| c == '\\' || c == '/';
    let mut parts: Vec<&str> = path.rsplitn(3, separator).collect();
    if parts.len() < 3 {
        return path.to_string();
    }
    parts.truncate(2);
    parts.reverse();
    let joint = std::path::MAIN_SEPARATOR_STR;
    format!("…{joint}{}", parts.join(joint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rapidcap_capture::DITHERS;

    #[test]
    fn the_dither_menu_offers_exactly_what_the_loader_accepts() {
        // Two lists of FFmpeg spellings in two crates. If they drift, a file
        // the loader accepts shows up here as an unticked select, or a choice
        // made here is refused on the next load.
        let offered: Vec<&str> = GIF_DITHER.iter().map(|(name, ..)| *name).collect();
        assert_eq!(offered, DITHERS);
    }

    #[test]
    fn every_table_name_has_an_uzbek_line() {
        // These reach `t` through a const table, out of sight of the scan in
        // `i18n`. Dither names other than `None` are proper names and stay.
        let keys = QUALITY
            .iter()
            .map(|quality| quality.name)
            .chain(GIF_DITHER.iter().map(|(_, _, blurb)| *blurb))
            .chain(GIF_PALETTE.iter().map(|(_, name)| *name))
            .chain(PRESETS.iter().map(|preset| preset.tagline))
            .chain(["None"]);
        for key in keys {
            assert!(crate::i18n::uz(key).is_some(), "no Uzbek line for {key:?}");
        }
    }

    #[test]
    fn the_dither_row_explains_the_choice_that_is_set() {
        let mut settings = Settings::default();
        assert_eq!(
            Select::GifDither.sub(&settings),
            Some("Smooth gradients at 256 colours".into())
        );

        Select::GifDither.choose(4, &mut settings);
        assert_eq!(settings.gif.dither, "bayer");
        assert_eq!(Select::GifDither.value(&settings), "Bayer");

        // A hand-edited name the screen does not know: the pill shows it back
        // rather than rounding it, and the row has no blurb to offer.
        settings.gif.dither = "sierra3".into();
        assert_eq!(Select::GifDither.value(&settings), "sierra3");
        assert_eq!(Select::GifDither.sub(&settings), None);
    }

    #[test]
    fn every_select_offers_its_own_default_back() {
        // A screen that cannot show the value the app ships with would tick
        // nothing on first open, which reads as a broken control rather than a
        // deliberate one.
        let settings = Settings::default();
        for select in [
            Select::VideoFps,
            Select::Quality,
            Select::GifFps,
            Select::GifDither,
            Select::AudioBitrate,
            Select::JpegThreshold,
            Select::ScreenshotDelay,
            Select::ScreenshotAfter,
        ] {
            assert!(
                select.current(&settings).is_some(),
                "{} does not offer its default",
                select.label()
            );
        }
    }

    #[test]
    fn choosing_a_quality_moves_all_three_keys_together() {
        let mut settings = Settings::default();
        Select::Quality.choose(0, &mut settings);
        assert_eq!(settings.video.bitrate, QUALITY[0].bitrate);
        assert_eq!(settings.video.preset, QUALITY[0].preset);
        assert_eq!(settings.video.tune, QUALITY[0].tune);
        assert_eq!(Select::Quality.current(&settings), Some(0));
    }

    #[test]
    fn a_hand_edited_value_is_shown_rather_than_rounded() {
        let mut settings = Settings::default();
        settings.video.fps = 47;
        assert_eq!(Select::VideoFps.current(&settings), None);
        assert_eq!(Select::VideoFps.value(&settings), "47 FPS");
        // And nothing is ticked, so the menu does not claim 47 is one of these.
        assert_eq!(menu::selected(&Select::VideoFps.entries(&settings)), None);
    }

    #[gpui::test]
    fn escape_shuts_an_open_menu_before_it_leaves_the_screen(cx: &mut gpui::TestAppContext) {
        let controller = cx.new(|_| {
            AppController::new(
                Settings::default(),
                rapidcap_capture::AppPaths::from_roots("C:/Documents", "C:/Roaming", "C:/Local"),
            )
        });
        let view = cx.new(|cx| SettingsView::new(cx, controller));

        // Nothing open: the press belongs to whoever asked, which is the window
        // and means Back.
        assert!(!view.update(cx, |view, cx| view.dismiss(cx)));

        view.update(cx, |view, cx| view.toggle(Select::VideoFps, cx));
        assert!(view.read_with(cx, |view, _| view.open.is_some()));
        // Open on the value already set, so the first arrow steps from 30 FPS.
        assert_eq!(
            view.read_with(cx, |view, _| view.open),
            Some((
                Select::VideoFps,
                Select::VideoFps.current(&Settings::default())
            ))
        );

        assert!(view.update(cx, |view, cx| view.dismiss(cx)));
        assert!(view.read_with(cx, |view, _| view.open.is_none()));
    }

    #[gpui::test]
    fn the_arrows_walk_a_menu_and_enter_takes_the_row_they_are_on(cx: &mut gpui::TestAppContext) {
        let controller = cx.new(|_| {
            AppController::new(
                Settings::default(),
                rapidcap_capture::AppPaths::from_roots("C:/Documents", "C:/Roaming", "C:/Local"),
            )
        });
        let view = cx.new(|cx| SettingsView::new(cx, controller.clone()));
        let entries = Select::VideoFps.entries(&Settings::default());
        let default = menu::selected(&entries).unwrap();

        // Closed, Down opens rather than stepping: there is nothing to step
        // through yet, and a first press that skips the current value would
        // make the row under the pointer disagree with the pill above it.
        view.update(cx, |view, cx| view.menu_step(Select::VideoFps, 1, cx));
        assert_eq!(
            view.read_with(cx, |view, _| view.open),
            Some((Select::VideoFps, Some(default)))
        );

        view.update(cx, |view, cx| view.menu_step(Select::VideoFps, 1, cx));
        assert_eq!(
            view.read_with(cx, |view, _| view.open),
            Some((Select::VideoFps, Some(default + 1)))
        );

        // Off the bottom and back to the top, which is the half of `step` that
        // a menu of four rows makes reachable in two presses.
        for _ in 0..entries.len() {
            view.update(cx, |view, cx| view.menu_step(Select::VideoFps, 1, cx));
        }
        assert_eq!(
            view.read_with(cx, |view, _| view.open),
            Some((Select::VideoFps, Some(default + 1)))
        );

        view.update(cx, |view, cx| view.menu_step(Select::VideoFps, -1, cx));
        view.update(cx, |view, cx| view.menu_confirm(Select::VideoFps, cx));
        assert_eq!(view.read_with(cx, |view, _| view.open), None);
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.settings().video.fps),
            VIDEO_FPS[default],
            "the row Enter was on, written"
        );

        // Enter on a closed select opens it, which is what the pill's
        // `aria_keyshortcuts` has claimed since the screen was built.
        view.update(cx, |view, cx| view.menu_confirm(Select::Quality, cx));
        assert!(view.read_with(cx, |view, _| matches!(
            view.open,
            Some((Select::Quality, _))
        )));

        // And a menu is only ever open on one select: arrowing into another
        // pill moves the menu rather than opening a second one over it.
        view.update(cx, |view, cx| view.menu_step(Select::GifFps, -1, cx));
        assert!(view.read_with(cx, |view, _| matches!(view.open, Some((Select::GifFps, _)))));
    }

    #[gpui::test]
    fn home_and_end_go_to_the_ends_of_an_open_menu_and_tab_shuts_it(cx: &mut gpui::TestAppContext) {
        let controller = cx.new(|_| {
            AppController::new(
                Settings::default(),
                rapidcap_capture::AppPaths::from_roots("C:/Documents", "C:/Roaming", "C:/Local"),
            )
        });
        let view = cx.new(|cx| SettingsView::new(cx, controller.clone()));
        let entries = Select::VideoFps.entries(&Settings::default());
        let last = entries.len() - 1;

        view.update(cx, |view, cx| view.toggle(Select::VideoFps, cx));
        view.update(cx, |view, cx| view.menu_edge(Select::VideoFps, -1, cx));
        assert_eq!(
            view.read_with(cx, |view, _| view.open),
            Some((Select::VideoFps, Some(last))),
            "End goes to the bottom row"
        );

        view.update(cx, |view, cx| view.menu_edge(Select::VideoFps, 1, cx));
        assert_eq!(
            view.read_with(cx, |view, _| view.open),
            Some((Select::VideoFps, Some(0))),
            "and Home back to the top, which for this menu is its first row"
        );

        // Tab takes the menu and nothing else. Reset stays armed, which is what
        // separates this from Escape.
        view.update(cx, |view, cx| {
            view.confirm_reset = true;
            assert!(view.close_menu(cx), "there was a menu to close");
            assert_eq!(view.open, None);
            assert!(
                view.confirm_reset,
                "Tab is not a change of mind about Reset"
            );
            assert!(!view.close_menu(cx), "and nothing to close the second time");
        });

        // Closed, Home leaves the menu shut rather than opening one: it is the
        // panel's Home, and the pill only had first refusal on it.
        view.update(cx, |view, cx| view.menu_edge(Select::VideoFps, 1, cx));
        assert_eq!(view.read_with(cx, |view, _| view.open), None);
    }

    /// The keys the handlers above are hung on.
    ///
    /// Without these four lines every one of them is dead code, which is what
    /// they were: `menu::step` was written, tested, and reachable from nothing.
    #[test]
    fn a_select_is_bound_to_the_keys_it_advertises() {
        let bindings = crate::window::key_bindings();
        for key in ["up", "down", "enter", "space", "home", "end"] {
            assert!(
                bindings.iter().any(|binding| {
                    binding
                        .keystrokes()
                        .iter()
                        .any(|stroke| stroke.inner().unparse() == key)
                        && binding.predicate().is_some_and(|predicate| {
                            predicate.to_string().contains("RapidCapSelect")
                        })
                }),
                "{key} does nothing on a select"
            );
        }
    }

    #[gpui::test]
    fn an_open_menu_paints(cx: &mut gpui::TestAppContext) {
        // The open menu is the one branch a switch-and-assert test never
        // reaches, and it is where the crashes live: `deferred`, `anchored`,
        // and a surface that has to carry a different `ElementId` from the pill
        // it hangs off, because the two are siblings.
        let controller = cx.new(|_| {
            AppController::new(
                Settings::default(),
                rapidcap_capture::AppPaths::from_roots("C:/Documents", "C:/Roaming", "C:/Local"),
            )
        });
        let window = cx.update(|cx| {
            let controller = controller.clone();
            cx.open_window(Default::default(), |cx_window, cx| {
                let _ = cx_window;
                cx.new(|cx| SettingsView::new(cx, controller))
            })
            .unwrap()
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();

        view.update(&mut cx, |view, cx| view.toggle(Select::Quality, cx));
        // The real draw loop rather than `VisualTestContext::draw`, which
        // paints inside an arena scope it then clears - a `deferred` child is
        // flushed after that scope closes, and reading it back panics on a
        // cleared arena. Nothing wrong with the menu; the shortcut just cannot
        // paint one.
        cx.run_until_parked();
    }

    #[test]
    fn a_folder_shows_the_end_of_its_path() {
        // Joined with the platform's own separator, whichever one the input
        // used: the tail is for reading, not for pasting into a shell.
        let joint = std::path::MAIN_SEPARATOR_STR;
        assert_eq!(
            folder_tail(r"C:\Users\inspire\Documents\RapidCap"),
            format!("…{joint}Documents{joint}RapidCap")
        );
        assert_eq!(
            folder_tail("/Users/inspire/Documents/RapidCap/Screenshots"),
            format!("…{joint}RapidCap{joint}Screenshots")
        );
        // Nothing to trim: shown whole rather than given a leading ellipsis
        // that hides nothing.
        assert_eq!(folder_tail(r"D:\Captures"), r"D:\Captures");
    }
}
