use gpui::{
    Anchor, Animation, AnimationExt, App, Bounds, Context, DispatchPhase, Entity, FocusHandle,
    FontWeight, KeyBinding, MouseButton, MouseMoveEvent, MouseUpEvent, Render, Role, SharedString,
    Subscription, Toggled, Window, WindowBounds, WindowHandle, WindowOptions, actions, anchored,
    canvas, deferred, div, prelude::*, px, size, svg,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rapidcap_capture::{
    CaptureCommand, CaptureEvent, CaptureFailure, CaptureKind, CaptureState, CaptureTarget,
    SavedOutput, Settings, write_clipboard_text,
};

use crate::controller::AppController;
use crate::controls;
use crate::gallery::GalleryView;
use crate::i18n::t;
use crate::icons::Icon;
use crate::menu;
use crate::motion;
use crate::platform::{
    drag_main_window, hide_main_window, lock_window_size, open_path, outside_update,
    place_main_window, remember_main_window, resize_main_window, shortcut_label, window_drag_grab,
};
use crate::settings_view::SettingsView;
use crate::theme;

actions!(
    rapidcap,
    [
        RegionAction,
        WindowAction,
        VideoAction,
        GifAction,
        GalleryAction,
        TabAction,
        TabPrevAction,
        FocusFirstAction,
        FocusLastAction,
        CountdownPrevAction,
        CountdownNextAction,
        SelectPrevAction,
        SelectNextAction,
        SelectConfirmAction,
        SelectFirstAction,
        SelectLastAction,
        EscapeAction,
        MinimizeAction,
        CloseAction,
        HidePanelAction,
        QuitAction
    ]
);

pub const CONTROL_IDS: [&str; 6] = [
    "capture-region",
    "capture-window",
    "record-video",
    "record-gif",
    "open-output",
    "toggle-audio",
];

/// The audio menu, built fresh from the settings and the last enumeration.
///
/// System audio is a pair of rows rather than a list of speakers, which is the
/// one place this parts from the design. Windows exposes no per-endpoint
/// loopback FFmpeg can open: `virtual-audio-capturer` is the only source that
/// hears the speakers, and it follows whatever the default playback device is.
/// A row per speaker would be a row nothing can record from.
///
/// `microphones` is `None` until the first enumeration comes back.
fn audio_entries(
    settings: &Settings,
    microphones: Option<&Result<Vec<String>, String>>,
) -> Vec<menu::Entry> {
    let audio = &settings.audio;
    let mut entries = vec![
        menu::Entry::Header(t("System audio").into()),
        menu::Entry::Item(menu::Item::new(AUDIO_SYSTEM_OFF, t("Off")).selected(!audio.enabled)),
        menu::Entry::Item(
            menu::Item::new(AUDIO_SYSTEM_ON, t("Default playback device")).selected(audio.enabled),
        ),
        menu::Entry::Separator,
        menu::Entry::Header(t("Microphone").into()),
    ];
    match microphones {
        // Opening the menu is what starts the enumeration, so its first frame
        // has nothing to list yet. Saying so beats the empty sentence, which
        // would claim there are no devices before anything had looked for one.
        None => entries.push(menu::Entry::Empty(t(LOOKING).into())),
        Some(Err(error)) => entries.push(menu::Entry::Empty(error.clone().into())),
        Some(Ok(devices)) => {
            entries.push(menu::Entry::Item(
                menu::Item::new(AUDIO_MIC_OFF, t("Off")).selected(audio.microphone.is_none()),
            ));
            if devices.is_empty() {
                entries.push(menu::Entry::Empty(t(NO_DEVICES).into()));
            }
            entries.extend(devices.iter().map(|device| {
                menu::Entry::Item(
                    menu::Item::new(format!("{AUDIO_MIC}{device}"), device.clone())
                        // The row truncates at the menu width, so the whole name
                        // has to stay readable somewhere.
                        .tooltip(device.clone())
                        .selected(audio.microphone.as_deref() == Some(device.as_str())),
                )
            }));
        }
    }
    entries
}

/// What taking the row with this id means.
///
/// A device id that has lost its prefix changes nothing rather than clearing
/// the microphone: an id this does not recognise is a bug in the list, and
/// silently switching the recording to something else would hide it.
fn choose_audio(id: &str, settings: &mut Settings) {
    match id {
        AUDIO_SYSTEM_OFF => settings.audio.enabled = false,
        AUDIO_SYSTEM_ON => settings.audio.enabled = true,
        AUDIO_MIC_OFF => settings.audio.microphone = None,
        device => {
            if let Some(name) = device.strip_prefix(AUDIO_MIC) {
                settings.audio.microphone = Some(name.to_string());
            }
        }
    }
}

/// What the audio chip reads as, given what a recording would actually pick up.
struct AudioSources {
    label: &'static str,
    aria: String,
    /// Whether anything at all would be recorded. Drives the icon and the
    /// toggled state, which are about sound reaching the file rather than about
    /// which of the two sources it came from.
    recording: bool,
}

fn audio_sources(system: bool, microphone: Option<&str>) -> AudioSources {
    let (label, aria) = match (system, microphone) {
        (false, None) => (t("No audio"), t("No audio").to_string()),
        (true, None) => (t("System audio"), t("System audio").to_string()),
        (false, Some(device)) => (
            t("Microphone"),
            t("Microphone: {device}").replace("{device}", device),
        ),
        (true, Some(device)) => (
            t("Audio + mic"),
            t("System audio and {device}").replace("{device}", device),
        ),
    };
    AudioSources {
        label,
        aria: t("{sources} — click to choose what a recording picks up")
            .replace("{sources}", &aria),
        recording: system || microphone.is_some(),
    }
}

/// What the audio menu says while the enumeration is still running.
const LOOKING: &str = "Looking for capture devices…";
/// What it says when the enumeration came back with nothing.
const NO_DEVICES: &str = "No capture devices found. Plug one in and reopen this menu.";

/// The rows of the audio menu, by id. Written on the way in and read on the
/// way back out, so the two halves are one edit apart rather than two lists
/// that can drift out of step.
const AUDIO_SYSTEM_OFF: &str = "audio-system-off";
const AUDIO_SYSTEM_ON: &str = "audio-system-on";
const AUDIO_MIC_OFF: &str = "audio-mic-off";
/// What a device row's id starts with. The rest of it is the DirectShow name,
/// which is exactly the string the recorder hands to FFmpeg.
const AUDIO_MIC: &str = "audio-mic:";

/// How long the saved chip sits in the footer before the folder chip returns.
///
/// Long enough to read a filename and reach for it, short enough that it is
/// gone before the next capture. A confirmation that has to be dismissed is
/// worse than no confirmation at all.
const SAVED_CHIP: Duration = Duration::from_secs(6);

/// Characters the saved chip can show. 152px of chip, less its padding, icon
/// and border, leaves about 100px of text, and 12px medium runs near six
/// pixels a character.
const SAVED_LABEL_MAX: usize = 16;

/// How much of the tail a trim keeps. `a7Kq.png` is exactly this long: the
/// extension, plus the guard that separates two captures of the same second.
const SAVED_LABEL_TAIL: usize = 8;

/// What the footer shows for the six seconds after a capture lands.
///
/// The summary is built once, when the event arrives, rather than on every
/// render: it stats the file, and the render path runs on every frame.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Saved {
    path: PathBuf,
    /// Set when the six seconds are up, for the 160ms it takes to fade out.
    /// The chip is still mounted through that, which is why the timer that
    /// sets this is not the one that clears it.
    expiring: bool,
    /// Replaces the state text in the status well. `00:42 · 12.4 MB` for a
    /// recording, `Copied` for a screenshot.
    summary: String,
}

impl Saved {
    fn new(output: &SavedOutput) -> Self {
        Self {
            path: output.path.clone(),
            expiring: false,
            summary: saved_summary(output),
        }
    }
}

/// Which screen the window is showing.
///
/// One window, not three: RapidCap is 400px wide and pinned to a corner, and a
/// second window for settings would be a second thing to find, move and close.
/// The titlebar swaps its leading half for a Back arrow, the body swaps whole,
/// and the window itself never moves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Screen {
    Panel,
    Settings,
    Gallery,
}

pub struct MainWindow {
    controller: Entity<AppController>,
    focus_handle: FocusHandle,
    screen: Screen,
    /// Built once at startup rather than on first open. It holds a scroll
    /// position and which menu is down, and both of those should survive a trip
    /// back to the panel.
    settings: Entity<SettingsView>,
    /// Held for the same reason as [`Self::settings`], plus one of its own: it
    /// caches the folder listing, so coming back from a file that was just
    /// opened does not re-read the disk.
    gallery: Entity<GalleryView>,
    /// Where the cursor grabbed the panel, while a titlebar drag is in flight.
    drag_grab: Option<(i32, i32)>,
    /// The confirmation the footer is currently showing, if one is up.
    saved: Option<Saved>,
    /// The highlighted row of the audio menu, while it is down. `Some(None)` is
    /// open with nothing highlighted, which is what a click rather than an
    /// arrow key opens it as.
    audio_menu: Option<Option<usize>>,
    /// Where the press that shut the audio menu from outside landed. The
    /// outside-press handler runs before the chip's click, so a press on the
    /// chip would shut the menu and the click would open it again.
    audio_menu_dismissed_at: Option<gpui::Point<gpui::Pixels>>,
    /// What the last enumeration found, and when. `None` is "not asked yet",
    /// which is every moment before the menu is first opened: enumerating runs
    /// FFmpeg, and a panel that does that at startup pays for a menu most
    /// sessions never open.
    microphones: Option<Result<Vec<String>, String>>,
    /// The capture drive is under 2 GB free. Read when the panel is shown,
    /// never per frame: it is a disk query.
    low_disk: bool,
    _controller_subscription: Subscription,
    _event_subscription: Subscription,
    _activation_subscription: Subscription,
}

impl MainWindow {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        controller: Entity<AppController>,
    ) -> Self {
        window.set_window_title("RapidCap");
        let controller_subscription = cx.observe(&controller, |_, _, cx| cx.notify());
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        // Alt+F4 and the close button do the same thing: quit. `cx.hide()` used
        // to stand in for "put it back in the tray", but it is a no-op on
        // Windows - the panel stayed put and the app had no way out at all. The
        // tray route is the minimise button, which really does hide the window.
        let close_controller = controller.clone();
        window.on_window_should_close(cx, move |_window, cx| {
            close_on_exit_request(&close_controller, cx);
            false
        });
        let event_subscription = cx.subscribe(&controller, |this, _, event: &CaptureEvent, cx| {
            let output = match event {
                CaptureEvent::OutputSaved(output) => output,
                CaptureEvent::OutputTrashed(trashed) => {
                    if this
                        .saved
                        .as_ref()
                        .is_some_and(|saved| &saved.path == trashed)
                    {
                        this.saved = None;
                        cx.notify();
                    }
                    return;
                }
                CaptureEvent::StateChanged(_) => return,
            };
            this.saved = Some(Saved::new(output));
            cx.notify();
            let path = output.path.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SAVED_CHIP).await;
                // A capture that saved inside the six seconds owns the chip
                // now, and has its own timer running. Only the one whose file
                // is still showing may take it down.
                let ours = this
                    .update(cx, |this, cx| {
                        let Some(saved) = this.saved.as_mut().filter(|saved| saved.path == path)
                        else {
                            return false;
                        };
                        saved.expiring = true;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !ours {
                    return;
                }
                // Unmounting on the same tick that starts the fade would fade
                // nothing: the chip has to outlive its own exit.
                cx.background_executor().timer(motion::CHIP_FADE).await;
                let _ = this.update(cx, |this, cx| {
                    if this.saved.as_ref().map(|saved| saved.path.as_path()) == Some(path.as_path())
                    {
                        this.saved = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        });
        // Brought back from the tray is the panel being shown again.
        let activation_subscription = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.screen == Screen::Panel {
                this.refresh_low_disk(cx);
            }
        });
        let low_disk = low_disk(&controller.read(cx).paths().capture_root);
        Self {
            screen: Screen::Panel,
            settings: cx.new({
                let controller = controller.clone();
                |cx| SettingsView::new(cx, controller)
            }),
            gallery: cx.new({
                let controller = controller.clone();
                |cx| GalleryView::new(cx, controller)
            }),
            controller,
            focus_handle,
            drag_grab: None,
            saved: None,
            audio_menu: None,
            audio_menu_dismissed_at: None,
            microphones: None,
            low_disk,
            _controller_subscription: controller_subscription,
            _event_subscription: event_subscription,
            _activation_subscription: activation_subscription,
        }
    }

    fn refresh_low_disk(&mut self, cx: &mut Context<Self>) {
        let low = low_disk(&self.controller.read(cx).paths().capture_root);
        if low != self.low_disk {
            self.low_disk = low;
            cx.notify();
        }
    }

    /// What a card should print under its name.
    fn shortcut(&self, command: CaptureCommand, cx: &App) -> Shortcut {
        Shortcut {
            label: shortcut_label(command).unwrap_or_default(),
            registered: self.controller.read(cx).hotkey_registered(command),
        }
    }

    #[cfg(test)]
    fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    fn dispatch(&mut self, command: CaptureCommand, cx: &mut Context<Self>) {
        let _ = self
            .controller
            .update(cx, |controller, cx| controller.dispatch(command, cx));
    }

    fn capture_region(&mut self, _: &RegionAction, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch(CaptureCommand::CaptureRegion, cx);
    }

    fn capture_window(&mut self, _: &WindowAction, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch(CaptureCommand::CaptureActiveWindow, cx);
    }

    fn toggle_video(&mut self, _: &VideoAction, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch(CaptureCommand::ToggleVideo, cx);
    }

    fn toggle_gif(&mut self, _: &GifAction, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch(CaptureCommand::ToggleGif, cx);
    }

    /// The footer chip, and the Enter on it.
    ///
    /// It goes to the gallery rather than to Explorer. The chip names the
    /// capture folder and the gallery *is* that folder, drawn in the app's own
    /// window instead of a file manager that opens behind an always-on-top
    /// panel; Explorer is still one button away, in the gallery's titlebar.
    fn open_gallery(&mut self, _: &GalleryAction, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Screen::Gallery, window, cx);
    }

    fn open_output(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = open_path(&self.controller.read(cx).paths().capture_root) {
            tracing::error!(%error, "open output folder");
        }
    }

    /// Preview the file the saved chip is offering, and take the chip down.
    ///
    /// It has done its job once it has been pressed, and leaving it up for the
    /// rest of the six seconds invites a second click on a file already open.
    /// It goes through the gallery so a delete in the preview fades the tile.
    fn open_saved(&mut self, cx: &mut Context<Self>) {
        let Some(saved) = self.saved.take() else {
            return;
        };
        cx.notify();
        self.gallery
            .update(cx, |gallery, cx| gallery.open(&saved.path, cx));
    }

    fn focus_next(&mut self, _: &TabAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_menu(cx) {
            return;
        }
        window.focus_next(cx);
    }

    fn focus_previous(&mut self, _: &TabPrevAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_menu(cx) {
            return;
        }
        window.focus_prev(cx);
    }

    /// Tab out of an open menu closes it and stops there.
    ///
    /// A menu is drawn over the row behind it, so tabbing on through would
    /// leave it hanging over a control the focus ring has already moved past.
    /// Unlike `Escape` this leaves an armed Reset armed: Tab is a move through
    /// the panel, not a change of mind about the button it is moving off.
    fn close_menu(&mut self, cx: &mut Context<Self>) -> bool {
        self.screen == Screen::Settings
            && self
                .settings
                .update(cx, |settings, cx| settings.close_menu(cx))
    }

    /// Home and End: the first and last control in the panel.
    ///
    /// There is no `focus_first`, but stepping forward from nothing focused
    /// lands on the first tab stop and stepping back from nothing lands on the
    /// last. Blurring first is how you get to nothing focused.
    fn focus_first(&mut self, _: &FocusFirstAction, window: &mut Window, cx: &mut Context<Self>) {
        window.blur();
        window.focus_next(cx);
    }

    fn focus_last(&mut self, _: &FocusLastAction, window: &mut Window, cx: &mut Context<Self>) {
        window.blur();
        window.focus_prev(cx);
    }

    fn countdown_previous(
        &mut self,
        _: &CountdownPrevAction,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_countdown(-1, cx);
    }

    fn countdown_next(&mut self, _: &CountdownNextAction, _: &mut Window, cx: &mut Context<Self>) {
        self.step_countdown(1, cx);
    }

    /// Move the countdown one slot along the track.
    ///
    /// Only reachable from the arrow keys: the group is a single tab stop, so
    /// this is the whole keyboard route to the two slots that are not lit.
    fn step_countdown(&mut self, delta: isize, cx: &mut Context<Self>) {
        let current = self.controller.read(cx).settings().countdown_seconds;
        let next = step_countdown(current, delta);
        self.controller
            .update(cx, |controller, cx| controller.set_countdown(next, cx));
    }
    /// Escape always goes somewhere, and never anywhere destructive.
    ///
    /// In order: an error is dismissed first, because it is the thing on
    /// screen; a run-up is cancelled, because nothing has been recorded yet; a
    /// recording is left entirely alone, including the panel it is running
    /// behind, because stopping one is deliberate or it is not a stop; and an
    /// idle panel goes to the tray.
    /// Switch screens, and put the keyboard where the new screen is.
    ///
    /// Focus has to move with the body: leaving it on the panel's root means
    /// the first Tab in settings lands on a control that is no longer drawn.
    pub(crate) fn show(&mut self, screen: Screen, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen == screen {
            return;
        }
        if self.screen == Screen::Gallery {
            self.gallery
                .update(cx, |gallery, cx| gallery.forget_thumbs(window, cx));
        }
        self.screen = screen;
        // Each screen has its own width as well as height, so Settings and
        // the gallery do not clip at the panel's 372. The platform call keeps
        // the top-left corner anchored and clamps to the work area.
        let (width, height) = match screen {
            Screen::Panel => (theme::PANEL_W, theme::PANEL_H),
            Screen::Settings => (theme::SETTINGS_W, theme::SETTINGS_H),
            Screen::Gallery => (theme::GALLERY_W, theme::GALLERY_H),
        };
        let (width, height) = (theme::scaled(width), theme::scaled(height));
        // On the next turn of the run loop, not here. This runs inside a GPUI
        // update, and on macOS `setFrame:` calls straight back into GPUI's
        // resize handler, which cannot borrow the app while this holds it: the
        // drawable grew but the layout kept the old viewport, so the gallery
        // drew into its top 288pt and left the rest of the window black.
        cx.foreground_executor()
            .spawn(async move { resize_main_window(width, height) })
            .detach();
        // On the way in, every time. The folder is shared with Explorer, the
        // shell and whatever else the user drags into it, so a listing from the
        // last visit is a guess about a folder this app does not own.
        if screen == Screen::Gallery {
            self.gallery.update(cx, |gallery, cx| gallery.reload(cx));
        }
        if screen == Screen::Panel {
            self.refresh_low_disk(cx);
        }
        if screen != Screen::Settings {
            self.settings
                .update(cx, |settings, cx| settings.stop_recording(cx));
        }
        let handle = match screen {
            Screen::Panel => self.focus_handle.clone(),
            Screen::Settings => self.settings.read(cx).focus_handle().clone(),
            Screen::Gallery => self.gallery.read(cx).focus_handle().clone(),
        };
        handle.focus(window, cx);
        cx.notify();
    }

    fn audio_entries(&self, cx: &App) -> Vec<menu::Entry> {
        audio_entries(
            self.controller.read(cx).settings(),
            self.microphones.as_ref(),
        )
    }

    /// Open the audio menu, or shut it again.
    fn toggle_audio_menu(&mut self, cx: &mut Context<Self>) {
        if self.audio_menu.take().is_some() {
            cx.notify();
            return;
        }
        let entries = self.audio_entries(cx);
        // Opens on the row it is already set to, so the first arrow press steps
        // from the current value rather than from the top.
        self.audio_menu = Some(menu::selected(&entries));
        cx.notify();
        // Enumerating shells out to FFmpeg, so it is asked once, on the first
        // open, and off the main thread. A device plugged in afterwards is
        // picked up by the next launch rather than by polling for one.
        if self.microphones.is_none() {
            cx.spawn(async move |this, cx| {
                let found = cx
                    .background_spawn(async { rapidcap_capture::microphones() })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.microphones = Some(found.map_err(|error| error.to_string()));
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Down and Up on the audio chip. Closed, either one opens the menu.
    fn audio_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(highlighted) = self.audio_menu else {
            self.toggle_audio_menu(cx);
            return;
        };
        let entries = self.audio_entries(cx);
        self.audio_menu = Some(menu::step(&entries, highlighted, delta));
        cx.notify();
    }

    /// Home and End on the audio chip.
    ///
    /// Open, they go to the ends of the menu. Closed, they mean what they mean
    /// everywhere else in the panel, so the press is handed on: the chip's
    /// binding is the more specific of the two and is offered the key first
    /// whether or not a menu is showing.
    fn audio_edge(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.audio_menu.is_none() {
            cx.propagate();
            return;
        }
        let entries = self.audio_entries(cx);
        self.audio_menu = Some(menu::step(&entries, None, delta));
        cx.notify();
    }

    /// Enter and Space on the audio chip. Open on nothing - which only a menu
    /// with no row left to take can be - shuts it.
    fn audio_confirm(&mut self, cx: &mut Context<Self>) {
        match self.audio_menu {
            Some(Some(index)) => self.choose_audio(index, cx),
            Some(None) => {
                self.audio_menu = None;
                cx.notify();
            }
            None => self.toggle_audio_menu(cx),
        }
    }

    /// Take the row at `index`, whatever it turns out to be.
    ///
    /// Decoded from the id rather than from the position, because the list is
    /// two groups long and its length moves with the machine's devices.
    fn choose_audio(&mut self, index: usize, cx: &mut Context<Self>) {
        let entries = self.audio_entries(cx);
        let Some(menu::Entry::Item(item)) = entries.get(index) else {
            return;
        };
        let id = item.id.clone();
        self.audio_menu = None;
        self.controller.update(cx, |controller, cx| {
            controller.edit_settings(|settings| choose_audio(&id, settings), cx);
        });
        cx.notify();
    }

    fn escape(&mut self, _: &EscapeAction, window: &mut Window, cx: &mut Context<Self>) {
        // Settings is in front of everything else on screen, so it answers
        // first: one press shuts an open menu or disarms Reset, the next goes
        // back to the panel. Only once the panel is showing again does Escape
        // mean what it means there.
        if self.screen == Screen::Settings {
            let handled = self
                .settings
                .update(cx, |settings, cx| settings.dismiss(cx));
            if !handled {
                self.show(Screen::Panel, window, cx);
            }
            return;
        }
        // The panel has one thing of its own to dismiss, and it sits in front of
        // the rest of that screen the same way a settings menu does.
        if self.screen == Screen::Panel && self.audio_menu.take().is_some() {
            cx.notify();
            return;
        }
        // The gallery has nothing of its own to dismiss - no menu, no armed
        // button - so its Escape is the Back arrow.
        if self.screen == Screen::Gallery {
            self.show(Screen::Panel, window, cx);
            return;
        }
        let to_tray = self.controller.update(cx, |controller, cx| {
            if controller.error().is_some() {
                controller.dismiss_error(cx);
                return false;
            }
            match controller.state() {
                CaptureState::Selecting(_) | CaptureState::Countdown(_, _) => {
                    if let Err(error) = controller.dispatch(CaptureCommand::Cancel, cx) {
                        tracing::error!(?error, "cancel on escape");
                    }
                    false
                }
                CaptureState::Recording(_)
                | CaptureState::Paused(_)
                | CaptureState::Finalizing(_) => false,
                CaptureState::Idle | CaptureState::Error(_) => true,
            }
        });
        if to_tray {
            outside_update(cx, hide_main_window);
        }
    }

    fn minimize(&mut self, _: &MinimizeAction, _: &mut Window, cx: &mut Context<Self>) {
        outside_update(cx, hide_main_window);
    }

    fn close(&mut self, _: &CloseAction, _: &mut Window, cx: &mut Context<Self>) {
        close_on_exit_request(&self.controller, cx);
    }
}

impl Render for MainWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let controller = self.controller.read(cx);
        let state = controller.state().clone();
        let target = controller.target().cloned();
        let video_fps = controller.settings().video.fps;
        let gif_fps = controller.settings().gif.fps;
        let countdown = controller.settings().countdown_seconds;
        let audio = controller.settings().audio.enabled;
        let microphone = controller.settings().audio.microphone.clone();
        // Built here rather than inside the footer closure, which cannot reach
        // `self` again once it has taken a listener.
        let audio_menu = self
            .audio_menu
            .map(|highlighted| (highlighted, self.audio_entries(cx)));
        let output = controller.paths().capture_root.display().to_string();
        let error = controller.error().cloned();
        let saved = self.saved.clone();
        let low_disk = self.low_disk;

        // Idle is what the controller returns to the moment a capture lands, so
        // the well would read "Ready" over the top of the chip that just
        // appeared. For as long as the chip is up, the well belongs to it.
        let status = match &saved {
            Some(saved) => saved.summary.clone(),
            None => status_text(&state, target.as_ref()),
        };
        let dot = status_dot(&state, target.is_some());
        let pulsing = matches!(&state, CaptureState::Recording(_));
        let video_label = recording_label(&state, CaptureKind::Video);
        let gif_label = recording_label(&state, CaptureKind::Gif);
        let recording_video = matches!(&state, CaptureState::Recording(CaptureKind::Video));
        let recording_gif = matches!(&state, CaptureState::Recording(CaptureKind::Gif));
        // While the overlay is up the panel steps back behind it: everything but
        // the card that armed it drops out of the way, and the chips go
        // entirely. The only thing left to say is how to get out, and the well
        // is already saying it.
        let selecting = matches!(&state, CaptureState::Selecting(_));

        theme::ui_text(div())
            .id("rapidcap-root")
            .accessibility_id("rapidcap.application")
            .role(Role::Application)
            .aria_label(t("RapidCap screen capture"))
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::capture_region))
            .on_action(cx.listener(Self::capture_window))
            .on_action(cx.listener(Self::toggle_video))
            .on_action(cx.listener(Self::toggle_gif))
            .on_action(cx.listener(Self::open_gallery))
            .on_action(cx.listener(Self::focus_next))
            .on_action(cx.listener(Self::focus_previous))
            .on_action(cx.listener(Self::focus_first))
            .on_action(cx.listener(Self::focus_last))
            .on_action(cx.listener(Self::countdown_previous))
            .on_action(cx.listener(Self::countdown_next))
            .on_action(cx.listener(Self::escape))
            .on_action(cx.listener(Self::minimize))
            .on_action(cx.listener(Self::close))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_body_glass())
            .text_color(theme::text_primary())
            .child(self.titlebar(cx))
            .children((self.screen == Screen::Settings).then(|| {
                // `min_h_0` or the scroll never engages: a flex child defaults
                // to its content's height, so the column would grow past the
                // window instead of scrolling inside it. `overflow_hidden`
                // clips scrolled rows at the bar's bottom edge instead of
                // letting them slide under it.
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.settings.clone())
            }))
            .children((self.screen == Screen::Gallery).then(|| {
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.gallery.clone())
            }))
            .children((self.screen == Screen::Panel).then(|| {
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::u(theme::SPACE_8))
                    .p(theme::u(theme::SPACE_12))
                    .child(self.header_row(video_fps, gif_fps, countdown, cx))
                    .child(
                        div()
                            .flex()
                            .gap(theme::u(theme::GAP_PANEL))
                            .child(
                                mode_card(
                                    CONTROL_IDS[0],
                                    "rapidcap.capture-region",
                                    "RapidCapRegion",
                                    Icon::Region,
                                    region_label(target.as_ref()),
                                    self.shortcut(CaptureCommand::CaptureRegion, cx),
                                    matches!(target, Some(CaptureTarget::Region(_))),
                                    false,
                                )
                                .when(card_dimmed(&state, CaptureKind::RegionScreenshot), |card| {
                                    card.opacity(theme::CARD_DIMMED)
                                })
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.dispatch(CaptureCommand::CaptureRegion, cx)
                                    },
                                )),
                            )
                            .child(
                                mode_card(
                                    CONTROL_IDS[1],
                                    "rapidcap.capture-window",
                                    "RapidCapWindow",
                                    Icon::Window,
                                    window_label(target.as_ref()),
                                    self.shortcut(CaptureCommand::CaptureActiveWindow, cx),
                                    matches!(target, Some(CaptureTarget::Window { .. })),
                                    false,
                                )
                                .when(
                                    card_dimmed(&state, CaptureKind::ActiveWindowScreenshot),
                                    |card| card.opacity(theme::CARD_DIMMED),
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.dispatch(CaptureCommand::CaptureActiveWindow, cx)
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(theme::u(theme::GAP_PANEL))
                            .child(
                                mode_card(
                                    CONTROL_IDS[2],
                                    "rapidcap.record-video",
                                    "RapidCapVideo",
                                    if recording_video {
                                        Icon::Stop
                                    } else {
                                        Icon::Video
                                    },
                                    video_label.to_string(),
                                    self.shortcut(CaptureCommand::ToggleVideo, cx),
                                    false,
                                    recording_video,
                                )
                                .when(card_dimmed(&state, CaptureKind::Video), |card| {
                                    card.opacity(theme::CARD_DIMMED)
                                })
                                .on_click(cx.listener(
                                    |this, _, _, cx| this.dispatch(CaptureCommand::ToggleVideo, cx),
                                )),
                            )
                            .child(
                                mode_card(
                                    CONTROL_IDS[3],
                                    "rapidcap.record-gif",
                                    "RapidCapGif",
                                    if recording_gif { Icon::Stop } else { Icon::Gif },
                                    gif_label.to_string(),
                                    self.shortcut(CaptureCommand::ToggleGif, cx),
                                    false,
                                    recording_gif,
                                )
                                .when(card_dimmed(&state, CaptureKind::Gif), |card| {
                                    card.opacity(theme::CARD_DIMMED)
                                })
                                .on_click(cx.listener(
                                    |this, _, _, cx| this.dispatch(CaptureCommand::ToggleGif, cx),
                                )),
                            ),
                    )
                    .child(match error {
                        // A failure takes the whole footer: nothing else there
                        // matters until the message has been read.
                        Some(failure) => self.error_bar(failure, cx).into_any_element(),
                        None => div()
                            .flex()
                            .items_center()
                            .gap(theme::u(theme::GAP_CHIP))
                            .h(theme::u(theme::CHIP_H))
                            .children((!selecting).then(|| {
                                let sources = audio_sources(audio, microphone.as_deref());
                                let open = audio_menu.is_some();
                                div()
                                    .relative()
                                    .flex()
                                    // The one footer label that is a fixed set
                                    // of strings, so it is the one that never
                                    // has to give up room: the filename beside
                                    // it absorbs the shrink instead.
                                    .flex_shrink_0()
                                    .child(
                                        chip(
                                            CONTROL_IDS[5],
                                            "rapidcap.toggle-audio",
                                            // The settings pills' context, so
                                            // the arrows, Enter, Space, Home
                                            // and End reach this menu on the
                                            // bindings that already exist.
                                            "RapidCapSelect",
                                            if sources.recording {
                                                Icon::AudioOn
                                            } else {
                                                Icon::AudioOff
                                            },
                                            sources.label.to_string(),
                                            sources.aria,
                                            Some(sources.recording),
                                        )
                                        .role(Role::ComboBox)
                                        .aria_expanded(open)
                                        .aria_keyshortcuts("Enter Space Up Down Home End")
                                        // The trigger is marked while its menu
                                        // is down. Applied rather than hovered
                                        // because the chip already spends its
                                        // one `hover` call, and GPUI panics on
                                        // a second.
                                        .when(open, |chip| chip.bg(theme::bg_hover()))
                                        .on_action(cx.listener(
                                            |this, _: &SelectNextAction, _, cx| {
                                                this.audio_step(1, cx)
                                            },
                                        ))
                                        .on_action(cx.listener(
                                            |this, _: &SelectPrevAction, _, cx| {
                                                this.audio_step(-1, cx)
                                            },
                                        ))
                                        .on_action(cx.listener(
                                            |this, _: &SelectFirstAction, _, cx| {
                                                this.audio_edge(1, cx)
                                            },
                                        ))
                                        .on_action(cx.listener(
                                            |this, _: &SelectLastAction, _, cx| {
                                                this.audio_edge(-1, cx)
                                            },
                                        ))
                                        .on_action(cx.listener(
                                            |this, _: &SelectConfirmAction, _, cx| {
                                                this.audio_confirm(cx)
                                            },
                                        ))
                                        .on_click(cx.listener(
                                            |this, event: &gpui::ClickEvent, _, cx| {
                                                let dismissed =
                                                    this.audio_menu_dismissed_at.take();
                                                if let gpui::ClickEvent::Mouse(click) = event
                                                    && dismissed == Some(click.down.position)
                                                {
                                                    return;
                                                }
                                                this.toggle_audio_menu(cx)
                                            },
                                        )),
                                    )
                                    .children(audio_menu.map(|(highlighted, entries)| {
                                        deferred(
                                            anchored()
                                                // Upward, unlike every other
                                                // menu in the product: the chip
                                                // that opens this one is in the
                                                // footer, and there is nothing
                                                // below it to hang off.
                                                .anchor(Anchor::BottomLeft)
                                                .offset(gpui::point(px(0.0), px(-4.0)))
                                                .snap_to_window_with_margin(px(8.0))
                                                .child(
                                                    menu::surface(
                                                        "rapidcap.audio-menu",
                                                        menu::WIDTH_WIDE,
                                                    )
                                                    // A click anywhere else
                                                    // shuts it, which is the
                                                    // half of a menu Escape
                                                    // does not cover.
                                                    .on_mouse_down_out(cx.listener(
                                                        |this, event: &gpui::MouseDownEvent, _, cx| {
                                                            this.audio_menu = None;
                                                            this.audio_menu_dismissed_at =
                                                                Some(event.position);
                                                            cx.notify();
                                                        },
                                                    ))
                                                    .children(entries.iter().enumerate().map(
                                                        |(index, entry)| {
                                                            let row = menu::entry(
                                                                entry,
                                                                highlighted == Some(index),
                                                            );
                                                            div()
                                                                .id(("audio-row", index))
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.choose_audio(index, cx)
                                                                    },
                                                                ))
                                                                .child(row)
                                                        },
                                                    )),
                                                ),
                                        )
                                    }))
                            }))
                            // The confirmation is a control, not a toast: it
                            // lands where the eye already is, it is pressable,
                            // and it expires on its own. It takes the folder
                            // chip's place rather than adding a slot, so the
                            // footer never reflows under the pointer.
                            .children((!selecting).then(|| {
                                match &saved {
                                    Some(saved) => chip(
                                        CONTROL_IDS[4],
                                        "rapidcap.open-saved",
                                        "RapidCapSaved",
                                        Icon::Saved,
                                        saved_label(&saved.path),
                                        t("Saved — open {path}")
                                            .replace("{path}", &saved.path.display().to_string()),
                                        None,
                                    )
                                    // Prominent, as the Mac chip is right after a save.
                                    .bg(theme::glass_tint(22.0))
                                    .on_click(cx.listener(|this, _, _, cx| this.open_saved(cx)))
                                    .with_animation(
                                        ("saved-chip", saved.expiring as usize),
                                        Animation::new(motion::CHIP_FADE),
                                        {
                                            let expiring = saved.expiring;
                                            move |chip, delta| {
                                                chip.opacity(if expiring {
                                                    1.0 - delta
                                                } else {
                                                    delta
                                                })
                                            }
                                        },
                                    )
                                    .into_any_element(),
                                    None => chip(
                                        CONTROL_IDS[4],
                                        "rapidcap.open-output",
                                        "RapidCapOutput",
                                        Icon::Folder,
                                        t("Captures").to_string(),
                                        t("Open {folder}").replace("{folder}", &output),
                                        None,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| this.open_output(cx)))
                                    .into_any_element(),
                                }
                            }))
                            // Fullscreen and Repeat area ship with no chord,
                            // so the panel is where they are reached.
                            .when(state == CaptureState::Idle, |row| {
                                row.child(
                                    controls::icon_button(
                                        "panel-capture-display",
                                        Icon::Viewfinder,
                                        t("Screenshot display"),
                                        {
                                            let view = cx.entity().downgrade();
                                            move |_, _, cx| {
                                                let _ = view.update(cx, |this, cx| {
                                                    this.dispatch(CaptureCommand::CaptureDisplay, cx)
                                                });
                                            }
                                        },
                                    ),
                                )
                                .child(
                                    controls::icon_button(
                                        "panel-repeat-area",
                                        Icon::Restart,
                                        t("Repeat area"),
                                        {
                                            let view = cx.entity().downgrade();
                                            move |_, _, cx| {
                                                let _ = view.update(cx, |this, cx| {
                                                    this.dispatch(CaptureCommand::RepeatArea, cx)
                                                });
                                            }
                                        },
                                    ),
                                )
                            })
                            .child(div().flex_1())
                            .when(low_disk, |row| {
                                row.child(crate::gallery::low_disk_chip().self_center())
                            })
                            .child(status_well(status, dot, pulsing))
                            .into_any_element(),
                    })
            }))
    }
}

impl MainWindow {
    /// The header, wired: each countdown slot writes `countdown_seconds`.
    fn header_row(
        &self,
        video_fps: u32,
        gif_fps: u32,
        countdown: u8,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // One tab stop for the whole control, arrows inside: three radio
        // buttons that each take a Tab is three quarters of the panel's tab
        // order spent on one setting. The group carries the focus and the
        // label; the slots carry only which of them is on.
        let mut track = div()
            .id("countdown")
            .accessibility_id("rapidcap.countdown")
            .key_context("RapidCapCountdown")
            .focusable()
            .tab_stop(true)
            .role(Role::RadioGroup)
            .aria_label(countdown_label(countdown))
            .aria_keyshortcuts("Left Right")
            .flex()
            .flex_none()
            .gap(theme::u(theme::SEG_PAD))
            .p(theme::u(theme::SEG_PAD))
            .rounded(theme::u(theme::RADIUS_PILL))
            .bg(theme::glass());
        for (index, choice) in AppController::COUNTDOWN_CHOICES.into_iter().enumerate() {
            track = track.child(countdown_slot(choice, index, choice == countdown).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.controller
                        .update(cx, |controller, cx| controller.set_countdown(choice, cx));
                }),
            ));
        }
        header(video_fps, gif_fps, track)
    }

    /// Amber, not red: red already means a capture is running, and an error bar
    /// in the same colour reads as one more recording indicator.
    fn error_bar(&self, failure: CaptureFailure, cx: &mut Context<Self>) -> impl IntoElement {
        let summarised = failure.is_summarised();
        let summary = failure.summary;
        // The raw text, verbatim, in the tooltip and - when the bar is not
        // already showing it - on the label a screen reader reads. The bar is
        // 36px, so those are the only two surfaces the untruncated error has.
        let detail = SharedString::from(failure.detail);
        let spoken = if summarised {
            SharedString::from(format!("{summary}: {detail}"))
        } else {
            SharedString::from(summary.clone())
        };
        // Retry re-runs the command the failure came from, so it is offered
        // whenever there was one, not per error kind: see `retry_command`.
        let retry = self.controller.read(cx).retry_command();
        div()
            .id("capture-error")
            .accessibility_id("rapidcap.error")
            .role(Role::Alert)
            .aria_label(spoken)
            .tooltip({
                let detail = detail.clone();
                move |_, cx| cx.new(|_| ErrorDetail(detail.clone())).into()
            })
            .min_h(theme::u(30.0))
            .px(theme::u(10.0))
            .flex()
            .items_center()
            .gap(theme::u(theme::GAP_PANEL))
            .rounded(theme::u(theme::RADIUS))
            .border(theme::u(theme::BORDER))
            .border_color(theme::warn())
            .bg(theme::warn_fill())
            .child(
                div()
                    .size(theme::u(7.0))
                    .flex_none()
                    .rounded(theme::u(theme::RADIUS_PILL))
                    .bg(theme::warn()),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .text_size(theme::u(theme::TEXT_SECONDARY))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::warn_text())
                    .child(summary),
            )
            .children(retry.map(|_| {
                ghost_button("error-retry", t("Retry")).on_click(cx.listener(|this, _, _, cx| {
                    this.controller
                        .update(cx, |controller, cx| controller.retry(cx));
                }))
            }))
            // Only when the bar is not already showing the whole error: a
            // button that copies what you can read is a button in the way.
            .children(summarised.then(|| {
                let detail = detail.clone();
                ghost_button("error-copy-log", t("Copy log")).on_click(move |_, _, _| {
                    // Best effort. A clipboard the user cannot write to is not
                    // a reason to replace the error they were reading.
                    if let Err(error) = write_clipboard_text(&detail) {
                        tracing::warn!(%error, "copy log failed");
                    }
                })
            }))
            .child(
                div()
                    .id("dismiss-error")
                    .accessibility_id("rapidcap.error-dismiss")
                    .role(Role::Button)
                    .aria_label(t("Dismiss"))
                    .size(theme::u(26.0))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(theme::u(theme::RADIUS_PILL))
                    .border_2()
                    .border_color(theme::warn())
                    .text_color(theme::warn_text())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::warn_fill()))
                    .active(|style| style.bg(theme::glass_pressed()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.controller
                            .update(cx, |controller, cx| controller.dismiss_error(cx));
                    }))
                    .child(Icon::Close.element(theme::u(13.0), theme::warn_text())),
            )
    }

    /// Feeds the live drag, from the window rather than from the titlebar.
    ///
    /// An element's `on_mouse_move` only fires while the cursor is inside that
    /// element's own hitbox. The window trails the cursor by a frame, so any
    /// quick flick lands the pointer off the 44px strip, the handler stops
    /// firing, and the window sticks where it was until the pointer wanders
    /// back - then it jumps. That is the drag "catching" partway through a
    /// move. Windows has already handed us the pointer through `SetCapture` for
    /// as long as the button is down, so a window-level listener sees every
    /// move, inside the strip or far outside it.
    ///
    /// `canvas` earns its place by being the one element whose paint callback
    /// runs where [`Window::on_mouse_event`] is legal to call. It draws
    /// nothing and takes no space.
    fn drag_listener(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let moved = cx.entity().downgrade();
        let released = moved.clone();
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let grab = moved.update(cx, |this, _| match this.drag_grab {
                        // A move with the button already up means the release
                        // happened somewhere we never heard about.
                        Some(_) if !event.dragging() => {
                            this.drag_grab = None;
                            None
                        }
                        grab => grab,
                    });
                    // After this event's update: the move sends
                    // `WM_WINDOWPOSCHANGED` to GPUI, which needs the app.
                    if let Ok(Some(grab)) = grab {
                        outside_update(cx, move || drag_main_window(grab));
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = released.update(cx, |this, _| this.drag_grab = None);
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// Custom titlebar. The strip is the drag surface; the buttons sit above it
    /// so their clicks are not swallowed by the move.
    ///
    /// The strip moves the window itself, from mouse down to mouse up. Neither
    /// of the two routes GPUI offers works here: `start_window_move` is a no-op
    /// on Windows, and a `WindowControlArea::Drag` hands the job to
    /// `DefWindowProc`'s modal move loop, which gets cancelled - see
    /// [`drag_main_window`]. The strip only records the grab; the moving is
    /// driven from [`Self::drag_listener`], which hears the whole gesture.
    fn titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = self.screen == Screen::Panel;
        div()
            // Never squeezed by the body: a shrunk bar put the gallery and
            // settings buttons against the top edge.
            .flex_none()
            .h(theme::u(theme::TITLEBAR_H))
            .flex()
            .items_center()
            // The panel's title row sits on the same glass as the body (Mac
            // `RootView.titleRow`); the other screens keep their bar.
            .when(!panel, |bar| bar.bg(theme::bg_titlebar()))
            // Leading, where the mark sits on the panel: the way back. On
            // macOS that corner belongs to the traffic lights, so the arrow
            // follows the same inset the mark does rather than a second rule.
            .children((!panel).then(|| {
                bar_button(
                    "titlebar-back",
                    t("Back to the panel"),
                    "RapidCapBack",
                    Icon::Back,
                )
                .ml(theme::u(theme::titlebar_leading()))
                .on_click(cx.listener(|this, _, window, cx| this.show(Screen::Panel, window, cx)))
            }))
            .child(
                div()
                    .id("titlebar-drag")
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(theme::u(theme::TITLEBAR_GAP))
                    .text_color(theme::text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.drag_grab = window_drag_grab()),
                    )
                    .child(self.drag_listener(cx))
                    // The same title inset as every other window.
                    .when(panel, |bar| bar.pl(theme::u(title_inset())))
                    // Air between the Back button's hover and the title.
                    .when(!panel, |bar| bar.pl(theme::u(theme::TITLEBAR_GAP)))
                    .child(title_text(match self.screen {
                        Screen::Panel => "RapidCap",
                        Screen::Settings => t("Settings"),
                        Screen::Gallery => t("Recent captures"),
                    })),
            )
            // The one app action the bar carries, and only on the screen that
            // is a folder. The design system keeps app actions out of the
            // titlebar, but "the same folder, in the file manager" is a way out
            // of this view rather than a thing done inside it - which is what
            // the leading Back arrow is too.
            .children((self.screen == Screen::Gallery).then(|| {
                bar_button(
                    "titlebar-output",
                    t("Open output folder"),
                    "RapidCapOutput",
                    Icon::Folder,
                )
                // Off the window edge on macOS, where nothing follows it; a
                // little apart from minimize on Windows.
                .mr(theme::u(if cfg!(target_os = "macos") { 8.0 } else { 4.0 }))
                .on_click(cx.listener(|this, _, _, cx| this.open_output(cx)))
            }))
            // Mac title row, panel only: gallery and settings as two round
            // glass buttons, 10px in from the window controls.
            .children(panel.then(|| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::u(theme::TITLE_GAP))
                    .mr(theme::u(theme::TITLE_PAD_R))
                    .child(
                        controls::icon_button(
                            "open-gallery",
                            Icon::Gallery,
                            t("Recent captures"),
                            cx.listener(|this, _, window, cx| {
                                this.open_gallery(&GalleryAction, window, cx)
                            }),
                        )
                        .accessibility_id("rapidcap.open-gallery"),
                    )
                    .child(
                        controls::icon_button(
                            "open-settings",
                            Icon::Settings,
                            t("Settings"),
                            cx.listener(|this, _, window, cx| {
                                this.show(Screen::Settings, window, cx)
                            }),
                        )
                        .accessibility_id("rapidcap.open-settings"),
                    )
            }))
            .children(self.window_controls(cx))
    }

    /// The trailing minimise and close pair, on the platforms that draw their
    /// own.
    ///
    /// macOS does not: its close, minimise and zoom are real AppKit buttons in
    /// the leading corner, and the panel shows those rather than a second set
    /// beside them - a hand-drawn imitation is the thing that reads as a ported
    /// Windows app. Their behaviour comes out right without wiring: the close
    /// button goes through `on_window_should_close`, which is already the same
    /// exit path as ours, and minimise means the Dock there the way it means
    /// the tray here.
    #[cfg(target_os = "macos")]
    fn window_controls(&self, _cx: &mut Context<Self>) -> Option<gpui::Div> {
        None
    }

    #[cfg(not(target_os = "macos"))]
    fn window_controls(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        Some(
            div()
                .flex()
                .flex_none()
                // Full bar height and flush to the top and right edges, as
                // Windows 11 caption buttons are: no gap between the two and
                // no gap above them.
                .h_full()
                .items_stretch()
                .child(
                    window_button(
                        "titlebar-minimize",
                        t("Minimize to tray"),
                        "RapidCapMinimize",
                        Icon::Minimize,
                        false,
                    )
                    .on_click(|_, _, cx| outside_update(cx, hide_main_window)),
                )
                .child(
                    window_button(
                        "titlebar-close",
                        t("Close"),
                        "RapidCapClose",
                        Icon::Close,
                        true,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        close_on_exit_request(&this.controller, cx);
                    })),
                ),
        )
    }
}

/// Header row, as Mac `PanelView.header`: "Countdown" label, the segmented
/// track, then one fps capsule for both rates pushed to the trailing edge.
/// No wordmark: the title row already says "RapidCap".
fn header(video_fps: u32, gif_fps: u32, countdown: impl IntoElement) -> impl IntoElement {
    div()
        .h(theme::u(theme::SEG_H + 2.0 * theme::SEG_PAD))
        .flex()
        .items_center()
        .gap(theme::u(theme::GAP_PANEL))
        .child(
            div()
                .flex_none()
                .text_size(theme::u(theme::TEXT_CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_secondary())
                .child(t("Countdown")),
        )
        .child(countdown)
        .child(div().flex_1().min_w(theme::u(4.0)))
        .child(badge(format!("{video_fps} fps · GIF {gif_fps}")))
}

/// Retry and Copy log on the error bar.
///
/// Filled rather than outlined, and 11px rather than the 12px of the message
/// beside it: the bar already carries an amber border and the loud text, and a
/// second border around a second emphasis reads as two errors.
fn ghost_button(id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .accessibility_id(format!("rapidcap.{id}"))
        .role(Role::Button)
        .h(theme::u(26.0))
        .px(theme::u(10.0))
        .flex()
        .flex_none()
        .items_center()
        .rounded(theme::u(theme::RADIUS_PILL))
        .bg(theme::warn_ghost())
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::warn_text())
        .cursor_pointer()
        .hover(|style| style.bg(theme::warn_ghost_hover()))
        .active(|style| style.bg(theme::glass_pressed()))
        .child(label)
}

/// One slot. Focusable only through the group above it, which owns the tab
/// stop and hands the arrows down.
fn countdown_slot(seconds: u8, index: usize, active: bool) -> gpui::Stateful<gpui::Div> {
    let colour = if active {
        gpui::white()
    } else {
        theme::text_secondary()
    };
    let id: &'static str = match seconds {
        0 => "countdown-off",
        3 => "countdown-3",
        5 => "countdown-5",
        _ => "countdown-10",
    };
    let slot = div()
        .id(id)
        .accessibility_id(id)
        .role(Role::RadioButton)
        .aria_label(countdown_label(seconds))
        .aria_selected(active)
        .aria_position_in_set(index + 1)
        .aria_size_of_set(AppController::COUNTDOWN_CHOICES.len())
        .h(theme::u(theme::SEG_H))
        .px(theme::u(theme::SEG_PX))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(theme::u(theme::RADIUS_PILL))
        // Selected is a solid accent drop with white text, no ring (Mac
        // `LiquidSegmented`).
        .when(active, |slot| slot.bg(theme::accent()))
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colour)
        .cursor_pointer()
        .hover(move |style| {
            if active {
                style
            } else {
                style.text_color(theme::text_primary())
            }
        })
        .active(move |style| {
            if active {
                style
            } else {
                style.bg(theme::glass_pressed())
            }
        });

    if seconds == 0 {
        slot.child(t("Off"))
    } else {
        slot.child(format!("{seconds}s"))
    }
}

/// The delay one slot along the track from `current`.
///
/// Wraps, the way a radio group does everywhere else. Three slots is short
/// enough that nobody walks off one end expecting a stop.
fn step_countdown(current: u8, delta: isize) -> u8 {
    let choices = AppController::COUNTDOWN_CHOICES;
    match choices.iter().position(|choice| *choice == current) {
        Some(index) => {
            choices[(index as isize + delta).rem_euclid(choices.len() as isize) as usize]
        }
        // A hand-edited settings file can hold a delay that is not on the
        // track, and then no slot is lit at all. The first arrow press puts it
        // back on, at whichever end it was pressed towards.
        None if delta > 0 => choices[0],
        None => choices[choices.len() - 1],
    }
}

/// What a countdown delay is called out loud, for the group and for its slots.
///
/// Shared so the group announces the delay that is set in the same words the
/// slot carrying it uses, rather than a screen reader reading two names for
/// one setting.
fn countdown_label(seconds: u8) -> String {
    if seconds == 0 {
        t("No countdown").to_string()
    } else {
        t("{n} second countdown").replace("{n}", &seconds.to_string())
    }
}

fn badge(label: String) -> impl IntoElement {
    div()
        .h(theme::u(theme::FPS_CHIP_H))
        .px(theme::u(8.0))
        .flex()
        .flex_none()
        .items_center()
        .rounded(theme::u(theme::RADIUS_PILL))
        .bg(theme::glass())
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .font_features(theme::tabular())
        .text_color(theme::text_secondary())
        .child(label)
}

/// A command's global chord, and whether the OS actually handed it over.
///
/// `RegisterHotKey` is first-come-first-served, so a chord that ShareX - or any
/// other running app - claimed first simply fails for RapidCap. The card keeps
/// working, because it is a button and not a key handler, but printing the
/// chord in plain grey beside it promises a key that will never fire.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Shortcut {
    label: String,
    registered: bool,
}

/// A capture target button. `armed` marks the current selection, `recording`
/// turns the card red — the card is the state indicator, there is no badge.
#[allow(clippy::too_many_arguments)]
fn mode_card(
    id: &'static str,
    accessibility_id: &'static str,
    context: &'static str,
    icon: Icon,
    label: String,
    shortcut: Shortcut,
    armed: bool,
    recording: bool,
) -> gpui::Stateful<gpui::Div> {
    // A chord another app owns must not be announced. A screen reader that
    // reads it out is offering the user a key that does nothing.
    let announced = if shortcut.registered {
        format!("Enter Space {}", shortcut.label)
    } else {
        "Enter Space".to_string()
    };
    // Mac `ModeCard`: the glyph turns accent on the lit card, the title
    // stays primary; a live recording paints both red.
    let (glyph, title) = if recording {
        (theme::rec(), theme::rec())
    } else if armed {
        (theme::accent(), theme::text_primary())
    } else {
        (theme::text_primary(), theme::text_primary())
    };
    div()
        .id(id)
        .accessibility_id(accessibility_id)
        .key_context(context)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label.clone())
        .aria_keyshortcuts(announced)
        .flex_1()
        .relative()
        .overflow_hidden()
        .h(theme::u(theme::CARD_H))
        // Mac VStack: glyph and shortcut badge across the top, the name pinned
        // to the bottom-left corner.
        .flex()
        .flex_col()
        .justify_between()
        .p(theme::u(theme::CARD_PAD))
        .rounded(theme::u(theme::RADIUS))
        .border(theme::u(theme::BORDER))
        .border_color(theme::glass_edge())
        .bg(if armed {
            theme::glass_tint(28.0)
        } else {
            theme::glass()
        })
        .text_color(title)
        .cursor_pointer()
        .hover(move |style| {
            if armed {
                style
            } else {
                style.bg(theme::glass_hover())
            }
        })
        .active(move |style| {
            if armed {
                style
            } else {
                style.bg(theme::glass_pressed())
            }
        })
        .focus_visible(|style| style.border_color(theme::accent()))
        .child(
            div()
                .h(theme::u(theme::CARD_ICON_BOX))
                .flex()
                .items_center()
                .justify_between()
                .gap(theme::u(4.0))
                .child(
                    div()
                        .size(theme::u(theme::CARD_ICON_BOX))
                        .flex()
                        .flex_none()
                        .items_center()
                        .child(icon.element(theme::u(theme::CARD_ICON), glyph)),
                )
                .child(shortcut_pill(shortcut)),
        )
        .child(
            div()
                .min_w(theme::u(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(theme::u(theme::TEXT_HEADING))
                .font_weight(FontWeight::SEMIBOLD)
                .child(label),
        )
}

/// The global shortcut, printed under the card's name.
///
/// Left-aligned under the name rather than floating in the card's top right
/// corner: `Ctrl+Shift+W` came within two pixels of the icon up there, and a
/// longer binding would have run straight through it.
fn shortcut_pill(shortcut: Shortcut) -> gpui::Div {
    div()
        // Shrinks before the card does: a long custom chord ends in "…" here,
        // and the card's aria-keyshortcuts still carries the whole chord.
        .min_w(theme::u(0.0))
        .max_w_full()
        .overflow_hidden()
        // Exact box: 17 tall, 6 each side. The line box is pinned to the full
        // 17 so the 10px text's (17-10)/2 = 3.5 above and below is split by
        // the font metrics, not by a 12px default line sitting 2.5px high.
        // No border in either state, so a taken chord keeps the same box and
        // only its colours change, plus a warning glyph before the chord.
        .px(theme::u(6.0))
        .h(theme::u(theme::BADGE_H))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::u(theme::pill_radius(theme::BADGE_H)))
        .bg(theme::glass())
        .text_size(theme::u(theme::TEXT_CAPTION))
        .line_height(theme::u(theme::BADGE_H))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text_secondary())
        // A chord another app owns is the plain chord in amber behind a small
        // warning glyph. Strike-through text read as a rendering glitch.
        .gap(theme::u(3.0))
        .when(!shortcut.registered, |pill| {
            pill.bg(theme::warn_ghost())
                .text_color(theme::warn_text())
                .child(Icon::Warning.element(theme::u(10.0), theme::warn()))
        })
        .child(
            div()
                .min_w(theme::u(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(shortcut.label),
        )
}

/// A raised pill. Raised because it is pressable — see `status_well` for the
/// read-only counterpart.
/// `toggled` is `None` for a chip that performs an action and `Some` for one
/// that carries a state, which is why it is not a plain `bool`: an action chip
/// is neither on nor off, and painting it as "off" would claim it is a toggle
/// nobody has switched on yet.
fn chip(
    id: &'static str,
    accessibility_id: &'static str,
    context: &'static str,
    icon: Icon,
    label: String,
    aria: String,
    toggled: Option<bool>,
) -> gpui::Stateful<gpui::Div> {
    let icon_colour = if toggled == Some(true) {
        theme::accent_text()
    } else {
        theme::text_muted()
    };
    let label_colour = if toggled == Some(false) {
        theme::text_off()
    } else {
        theme::text_label()
    };
    div()
        .id(id)
        .accessibility_id(accessibility_id)
        .key_context(context)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(aria)
        .aria_keyshortcuts("Enter Space")
        .when_some(toggled, |this, on| {
            this.aria_toggled(if on { Toggled::True } else { Toggled::False })
        })
        // Shrinkable, and `min_w(0)` so flexbox is allowed to take it below its
        // content width. The footer is three fixed pills and a spacer inside a
        // 400px panel, and the widths are text: measured with the macOS system
        // font the row came out ~440px and the status well - the one part of
        // the footer that is a live readout - was the part clipped off the
        // right edge. Shrinking here ellipsises a filename instead.
        .min_w(theme::u(0.0))
        .h(theme::u(theme::CHIP_H))
        .max_w(theme::u(theme::CHIP_MAX_W))
        .px(theme::u(theme::CHIP_PX))
        .flex()
        .items_center()
        .gap(theme::u(theme::GAP_CHIP))
        .rounded(theme::u(theme::RADIUS_PILL))
        .border(theme::u(theme::BORDER))
        .relative()
        .border_color(theme::glass_edge())
        .bg(theme::glass())
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(label_colour)
        .cursor_pointer()
        .hover(|style| style.bg(theme::glass_hover()))
        .active(|style| style.bg(theme::glass_pressed()))
        .focus_visible(|style| style.border_color(theme::accent()))
        .overflow_hidden()
        .child(
            div()
                .flex_none()
                .text_color(icon_colour)
                .child(icon.element(theme::u(10.0), icon_colour)),
        )
        .child(
            // One line, always. Without this the label wraps inside a pill
            // fixed at `CHIP_H`, and a two-line filename came out clipped
            // through the middle of both lines.
            div()
                .min_w(theme::u(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        )
}

/// Read-only and never focusable: bare dot and text, no fill or border, as
/// the Mac `StatusWell` draws it.
/// Under 2 GB free on the drive holding `root`.
fn low_disk(root: &std::path::Path) -> bool {
    crate::gallery::free_space(root).is_some_and(|free| free < 2 * 1024 * 1024 * 1024)
}

fn status_well(status: String, dot: gpui::Hsla, pulsing: bool) -> impl IntoElement {
    div()
        .id("capture-status")
        .role(Role::Status)
        .aria_label(status.clone())
        .flex_none()
        .h(theme::u(theme::STATUS_H))
        .px(theme::u(4.0))
        .flex()
        .items_center()
        .gap(theme::u(theme::GAP_CHIP))
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .font_features(theme::tabular())
        .text_color(theme::text_secondary())
        .child(motion::status_dot(
            "status-pulse",
            theme::STATUS_DOT,
            dot,
            pulsing,
        ))
        .child(status)
}

/// The close fill takes the window's own corner radius on its top-right
/// corner and nothing else: square, the red overran DWM's rounded corner; any
/// larger arc left a lune of bare titlebar inside it.
///
/// Borderless: the titlebar already has an edge, and a second one around each
/// glyph reads as a nested frame. Hover fill is what separates the buttons.
///
/// The last stops in the tab order, after the work. Each takes its own
/// `key_context` rather than sharing one, because Enter on the close button
/// must not also be Enter on the minimize button sitting beside it.
fn window_button(
    id: &'static str,
    label: &'static str,
    context: &'static str,
    icon: Icon,
    close: bool,
) -> gpui::Stateful<gpui::Div> {
    // Windows 11 caption-button colours. Every state restyles the glyph as
    // well as the fill: an `svg` takes its colour from its own style, so the
    // parent's hover `text_color` never reached it and the glyph sat grey on
    // the red. Pressed keeps the hover glyph: `Svg` has no `group_active`.
    let (hover_bg, active_bg, hover_glyph) = if close {
        (
            gpui::rgb(0xc42b1c).into(),
            gpui::rgb(0xb22a1b).into(),
            gpui::white(),
        )
    } else {
        (
            gpui::white().opacity(0.08),
            gpui::white().opacity(0.05),
            theme::text_primary(),
        )
    };
    let group: SharedString = format!("{id}-group").into();
    div()
        .id(id)
        .group(group.clone())
        .accessibility_id(id)
        .key_context(context)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label)
        .aria_keyshortcuts("Enter Space")
        // 46 x full bar (28 on the panel): with the 12px glyph below the
        // insets are (46-12)/2 = 17 and (28-12)/2 = 8, whole pixels both
        // ways, so the glyph sits exactly in the middle.
        .w(theme::u(WIN_CAPTION_W))
        .h_full()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .cursor_pointer()
        // One `hover` call per element: GPUI panics on a second.
        .hover(move |style| style.bg(hover_bg))
        .active(move |style| style.bg(active_bg))
        .when(close, |button| {
            button.rounded_tr(theme::u(theme::RADIUS_FRAME))
        })
        // Inside rather than outside, which is the one place in the app that
        // is true. These sit flush in the top right corner of the window, so
        // a ring drawn clear of the button would be clipped by the edges.
        .border_2()
        .border_color(gpui::transparent_black())
        .focus_visible(|style| style.border_color(theme::accent()))
        .child(
            svg()
                .path(icon.source())
                .size(theme::u(WIN_CAPTION_GLYPH))
                .flex_none()
                .text_color(theme::text_secondary())
                .group_hover(group, move |style| style.text_color(hover_glyph)),
        )
}

/// The caption bar of the editor and preview windows: the panel's dark strip,
/// title and caption buttons, acting on whichever window it sits in.
///
/// These windows move with `WindowControlArea::Drag` rather than the panel's
/// hand-rolled drag: they are ordinary resizable windows, so the system move
/// loop also gives them snap and double-click maximise.
pub(crate) fn window_titlebar(title: impl Into<SharedString>) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(theme::u(theme::TITLEBAR_H))
        .bg(theme::bg_titlebar())
        .child(
            div()
                .id("titlebar-drag")
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .pl(theme::u(title_inset()))
                .window_control_area(gpui::WindowControlArea::Drag)
                .min_w_0()
                .child(title_text(title)),
        )
        .when(cfg!(not(target_os = "macos")), |bar| {
            bar.child(
                div()
                    .flex()
                    .flex_none()
                    .h_full()
                    .items_stretch()
                    .child(
                        window_button(
                            "titlebar-minimize",
                            t("Minimize"),
                            "RapidCapMinimize",
                            Icon::Minimize,
                            false,
                        )
                        .on_action(|_: &MinimizeAction, window, _| window.minimize_window())
                        .on_click(|_, window, _| window.minimize_window()),
                    )
                    .child(
                        window_button(
                            "titlebar-close",
                            t("Close"),
                            "RapidCapClose",
                            Icon::Close,
                            true,
                        )
                        .on_action(|_: &CloseAction, window, _| window.remove_window())
                        .on_click(|_, window, _| window.remove_window()),
                    ),
            )
        })
}

/// Leading inset of the title in every titlebar: clears the traffic lights on
/// macOS, lines up with the content's side inset elsewhere.
fn title_inset() -> f32 {
    if cfg!(target_os = "macos") {
        theme::titlebar_leading()
    } else {
        theme::SPACE_12
    }
}

/// The one window-title style (Mac `RootView.titleRow`): [`theme::TEXT_TITLE`] semibold secondary.
fn title_text(title: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(theme::u(theme::TEXT_TITLE))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_secondary())
        .truncate()
        .child(title.into())
}

/// `TitlebarOptions` that hide the system caption so [`window_titlebar`] can
/// draw; macOS keeps its traffic lights, placed into the bar.
pub(crate) fn custom_titlebar_options(title: &'static str) -> gpui::TitlebarOptions {
    gpui::TitlebarOptions {
        title: Some(title.into()),
        appears_transparent: true,
        #[cfg(target_os = "macos")]
        traffic_light_position: Some(gpui::point(
            theme::u(theme::TRAFFIC_LIGHT_X),
            theme::u(theme::TRAFFIC_LIGHT_Y),
        )),
        #[cfg(not(target_os = "macos"))]
        traffic_light_position: None,
    }
}

/// Caption button width and glyph: Windows 11's 46px buttons, with an even
/// glyph so the centring lands on whole pixels.
const WIN_CAPTION_W: f32 = 46.0;
const WIN_CAPTION_GLYPH: f32 = 12.0;

/// Back and Open output folder: titlebar buttons that are not window controls.
///
/// Same glyph and colours as [`window_button`], but not flush and not square.
/// Those two sit mid-bar, beside text, where a full-height square hover ran
/// straight into the title with no air between them; an inset rounded fill
/// reads as a button sitting in the bar instead of a slab cut out of it.
fn bar_button(
    id: &'static str,
    label: &'static str,
    context: &'static str,
    icon: Icon,
) -> gpui::Stateful<gpui::Div> {
    window_button(id, label, context, icon, false)
        .w(theme::u(theme::BAR_BTN))
        .h(theme::u(theme::BAR_BTN))
        .rounded(theme::u(theme::BAR_BTN_RADIUS))
}

/// The one place that decides what Alt+F4 and the close button do.
///
/// Both used to call `cx.quit()` outright, which killed a running recording
/// mid-take and left the encoder's part file behind — the tray's Exit item has
/// always refused to quit under a live capture, and these two disagreed with
/// it. Under a live capture, close now does what the tray does when the panel
/// is in the way: hides it. The recording keeps running and the tray icon keeps
/// carrying its state, so there is still a way to stop the take and then a way
/// out.
pub fn close_on_exit_request(controller: &Entity<AppController>, cx: &mut App) {
    if controller.read(cx).state().blocks_exit() {
        outside_update(cx, hide_main_window);
    } else {
        cx.quit();
    }
}

/// The raw failure text, on hover over the error bar.
///
/// GPUI has the tooltip machinery but ships no tooltip view - Zed's lives in
/// its own crate - so the panel brings its own. Deliberately unbounded in
/// height: an FFmpeg failure is several lines and clipping it here would put
/// the detail nowhere at all.
struct ErrorDetail(SharedString);

impl Render for ErrorDetail {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(theme::u(320.0))
            .px(theme::u(10.0))
            .py(theme::u(7.0))
            .rounded(theme::u(theme::RADIUS))
            .border_1()
            .border_color(theme::border_card())
            .bg(theme::bg_card())
            .shadow(theme::floating())
            .text_size(theme::u(theme::TEXT_SECONDARY))
            .text_color(theme::text_primary())
            .child(self.0.clone())
    }
}

/// Whether a mode card should step back behind an open overlay.
///
/// Keyed on the kind being selected rather than on the armed target: a region
/// capture starts with no target at all, so the card that opened the overlay
/// would otherwise fade along with the three it is not.
fn card_dimmed(state: &CaptureState, card: CaptureKind) -> bool {
    matches!(state, CaptureState::Selecting(active) if *active != card)
}

/// Written strings, one per state. Never `format!("{state:?}")` — a user should
/// not be able to read a Rust type off the panel.
fn status_text(state: &CaptureState, target: Option<&CaptureTarget>) -> String {
    match state {
        CaptureState::Idle => match target {
            Some(CaptureTarget::Region(region)) => t("Selected {w} × {h}")
                .replace("{w}", &region.width.to_string())
                .replace("{h}", &region.height.to_string()),
            Some(CaptureTarget::Window { process_name, .. }) => {
                t("Selected {name}").replace("{name}", process_name)
            }
            None => t("Ready").to_string(),
        },
        CaptureState::Selecting(_) => t("Selecting · Esc to cancel").to_string(),
        CaptureState::Countdown(kind, seconds) => t("{kind} starts in {n}")
            .replace("{kind}", kind_noun(*kind))
            .replace("{n}", &seconds.to_string()),
        CaptureState::Recording(kind) => t("Recording {kind}").replace("{kind}", kind_noun(*kind)),
        CaptureState::Paused(kind) => t("Paused {kind}").replace("{kind}", kind_noun(*kind)),
        CaptureState::Finalizing(kind) => {
            t("Finalizing {kind}…").replace("{kind}", kind_noun(*kind))
        }
        CaptureState::Error(failure) => failure.summary.clone(),
    }
}

/// Red while capturing, accent once a target is armed, otherwise neutral.
fn status_dot(state: &CaptureState, has_target: bool) -> gpui::Hsla {
    match state {
        CaptureState::Recording(_) | CaptureState::Countdown(_, _) => theme::rec(),
        CaptureState::Paused(_) | CaptureState::Finalizing(_) => theme::text_pill(),
        CaptureState::Error(_) => theme::warn(),
        CaptureState::Selecting(_) => theme::accent(),
        CaptureState::Idle if has_target => theme::accent(),
        CaptureState::Idle => theme::text_muted(),
    }
}

fn kind_noun(kind: CaptureKind) -> &'static str {
    match kind {
        CaptureKind::Video => "Video",
        CaptureKind::Gif => "GIF",
        CaptureKind::RegionScreenshot => t("Region"),
        CaptureKind::ActiveWindowScreenshot => t("Window"),
        CaptureKind::Text => t("Text"),
        CaptureKind::Pin => t("Pin"),
        CaptureKind::Measure => t("Measure"),
    }
}

/// The armed region replaces the label with its size — the card carries the
/// selection instead of a separate readout.
fn region_label(target: Option<&CaptureTarget>) -> String {
    match target {
        Some(CaptureTarget::Region(region)) => format!("{} × {}", region.width, region.height),
        _ => t("Region").to_string(),
    }
}

fn window_label(target: Option<&CaptureTarget>) -> String {
    match target {
        Some(CaptureTarget::Window { process_name, .. }) => process_name.clone(),
        _ => t("Window").to_string(),
    }
}

/// The filename, for the saved chip. Falls back to the whole path rather than
/// to an empty chip: a path with no final component is not a file we saved, so
/// showing it is more use than showing nothing.
///
/// Names carry a timestamp now, which does not fit a 152px chip. The chip is
/// `overflow_hidden`, so an untrimmed name is clipped mid-character and loses
/// its extension - the one part that says what was captured. Trim from the
/// middle instead: the process name survives at the front, the extension and
/// the collision guard at the back, and the tooltip still carries the whole
/// path.
fn saved_label(path: &Path) -> String {
    let Some(name) = path.file_name() else {
        return path.display().to_string();
    };
    middle_trim(&name.to_string_lossy(), SAVED_LABEL_MAX, SAVED_LABEL_TAIL)
}

/// Trim `text` to `max` characters by taking a bite out of its middle.
///
/// Counted in characters rather than bytes, so a name in Cyrillic is trimmed
/// where it looks trimmed and never split through a code point. `tail` is what
/// survives at the end; the ellipsis costs one of the `max`.
pub(crate) fn middle_trim(text: &str, max: usize, tail: usize) -> String {
    debug_assert!(max > tail, "a trim has to leave room for the head");
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max - 1 - tail).collect();
    let end: String = text.chars().skip(count - tail).collect();
    format!("{head}…{end}")
}

/// What the status well reads while the chip is up.
///
/// A recording gets its length and its size, the two things checked before a
/// clip is sent anywhere. A screenshot has no length, so it reports the
/// clipboard instead - that is the part of a screenshot a user acts on next.
/// A file that cannot be stat'd reports only what is still known rather than
/// inventing a size.
fn saved_summary(output: &SavedOutput) -> String {
    let size = std::fs::metadata(&output.path)
        .map(|meta| meta.len())
        .ok()
        .map(file_size);
    match (output.recorded, size) {
        (Some(recorded), Some(size)) => format!("{} · {size}", clock(recorded)),
        (Some(recorded), None) => clock(recorded),
        (None, _) if output.copied => t("Copied").to_string(),
        (None, Some(size)) => t("Saved · {size}").replace("{size}", &size),
        (None, None) => t("Saved").to_string(),
    }
}

/// `00:42`, and `1:02:07` once a recording passes an hour. Minutes and seconds
/// are always two digits so the well does not reflow while it is being read.
fn clock(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    if hours == 0 {
        format!("{minutes:02}:{seconds:02}")
    } else {
        format!("{hours}:{minutes:02}:{seconds:02}")
    }
}

/// `12.4 MB`, in the units and to the precision Explorer uses, so the number
/// matches what the user sees when they go looking for the file.
///
/// Three significant digits: `1.00 KB`, `12.4 MB`, `123 MB`. That keeps the
/// well a near-constant width without dropping the digit that distinguishes a
/// clip worth sending from one that is not.
fn file_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    let decimals = if size < 10.0 {
        2
    } else if size < 100.0 {
        1
    } else {
        0
    };
    format!("{size:.decimals$} {}", UNITS[unit])
}

fn recording_label(state: &CaptureState, kind: CaptureKind) -> &'static str {
    match state {
        CaptureState::Countdown(active, _) if *active == kind => {
            if kind == CaptureKind::Video {
                t("Cancel Video")
            } else {
                t("Cancel GIF")
            }
        }
        CaptureState::Recording(active)
        | CaptureState::Paused(active)
        | CaptureState::Finalizing(active)
            if *active == kind =>
        {
            if kind == CaptureKind::Video {
                t("Stop Video")
            } else {
                t("Stop GIF")
            }
        }
        _ if kind == CaptureKind::Video => "Video",
        _ => "GIF",
    }
}

pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("tab", TabAction, None),
        KeyBinding::new("shift-tab", TabPrevAction, None),
        KeyBinding::new("enter", RegionAction, Some("RapidCapRegion")),
        KeyBinding::new("space", RegionAction, Some("RapidCapRegion")),
        KeyBinding::new("enter", WindowAction, Some("RapidCapWindow")),
        KeyBinding::new("space", WindowAction, Some("RapidCapWindow")),
        KeyBinding::new("enter", VideoAction, Some("RapidCapVideo")),
        KeyBinding::new("space", VideoAction, Some("RapidCapVideo")),
        KeyBinding::new("enter", GifAction, Some("RapidCapGif")),
        KeyBinding::new("space", GifAction, Some("RapidCapGif")),
        KeyBinding::new("enter", GalleryAction, Some("RapidCapGallery")),
        KeyBinding::new("space", GalleryAction, Some("RapidCapGallery")),
        KeyBinding::new("enter", MinimizeAction, Some("RapidCapMinimize")),
        KeyBinding::new("space", MinimizeAction, Some("RapidCapMinimize")),
        KeyBinding::new("enter", CloseAction, Some("RapidCapClose")),
        KeyBinding::new("space", CloseAction, Some("RapidCapClose")),
        // Inside the segmented control only. Bound to its context rather than
        // globally so the arrows stay free everywhere else in the panel.
        KeyBinding::new("left", CountdownPrevAction, Some("RapidCapCountdown")),
        KeyBinding::new("right", CountdownNextAction, Some("RapidCapCountdown")),
        KeyBinding::new("up", SelectPrevAction, Some("RapidCapSelect")),
        KeyBinding::new("down", SelectNextAction, Some("RapidCapSelect")),
        KeyBinding::new("enter", SelectConfirmAction, Some("RapidCapSelect")),
        KeyBinding::new("space", SelectConfirmAction, Some("RapidCapSelect")),
        // Home and End mean the ends of the menu while one is open and the ends
        // of the panel while none is. Bound here as well as globally because
        // the more specific context wins outright: the global binding never
        // fires on a focused pill, so the pill's handler has to cover both.
        KeyBinding::new("home", SelectFirstAction, Some("RapidCapSelect")),
        KeyBinding::new("end", SelectLastAction, Some("RapidCapSelect")),
        KeyBinding::new("home", FocusFirstAction, None),
        KeyBinding::new("end", FocusLastAction, None),
        KeyBinding::new("escape", EscapeAction, None),
        // Command-W and Command-Q, the two chords every Mac user tries first.
        // They are not Windows chords - Alt+F4 is the close there, and it is
        // handled by the window manager rather than by a binding - so this pair
        // is macOS-only. The menu bar built from these in `main` is what puts
        // the shortcut text next to the items and what makes the keys fire at
        // all: AppKit routes Command chords through the main menu before any
        // window sees them.
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-w", HidePanelAction, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-q", QuitAction, None),
    ]
}

/// The panel's `HWND`, straight from GPUI. The platform helpers need it to
/// place, pin, hide and drag a window GPUI will not do those things to itself.
fn panel_hwnd(window: &Window) -> Option<isize> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(isize::from(handle.hwnd)),
        RawWindowHandle::AppKit(handle) => Some(handle.ns_view.as_ptr() as isize),
        _ => None,
    }
}

pub fn open_main_window(
    cx: &mut App,
    controller: Entity<AppController>,
    show: bool,
) -> anyhow::Result<WindowHandle<MainWindow>> {
    let compact_size = size(theme::u(theme::PANEL_W), theme::u(theme::PANEL_H));
    let bounds = Bounds::centered(None, compact_size, cx);
    let handle = cx.open_window(
        WindowOptions {
            focus: show,
            show,
            app_id: Some("com.inspire.rapidcap".into()),
            // `appears_transparent` hides the system titlebar so the custom one
            // can draw. `titlebar: None` does the same on paper, but on Windows
            // it creates a window that never becomes visible.
            //
            // The traffic lights survive that on macOS and are the controls the
            // panel uses, so they are placed into our own 30px bar rather than
            // left where AppKit puts them for its 28pt one.
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("RapidCap".into()),
                appears_transparent: true,
                #[cfg(target_os = "macos")]
                traffic_light_position: Some(gpui::point(
                    theme::u(theme::TRAFFIC_LIGHT_X),
                    theme::u(theme::TRAFFIC_LIGHT_Y),
                )),
                #[cfg(not(target_os = "macos"))]
                traffic_light_position: None,
            }),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // Mica behind a translucent body, the closest GPUI gets to Liquid
            // Glass (spec §7).
            window_background: theme::window_background(),
            ..Default::default()
        },
        |window, cx| cx.new(|cx| MainWindow::new(window, cx, controller)),
    )?;
    handle.update(cx, |_view, window, _cx| window.resize(compact_size))?;
    // Fixed size. Every metric in the design system is absolute, so a resizable
    // panel can only be the right layout at one width - and the error bar takes
    // over the footer slot instead of adding a row, so no state needs more room.
    //
    // The panel is also placed by hand: GPUI's own initial bounds are a coin
    // toss here, see `place_main_window`. Queued rather than called straight
    // out, because `Window::resize` above defers its `SetWindowPos` onto the
    // foreground executor - place the panel before that runs and GPUI's
    // half-screen default wins the race about one launch in five.
    if let Some(hwnd) = handle.update(cx, |_view, window, _cx| panel_hwnd(window))? {
        remember_main_window(hwnd);
        // Lock first: dropping `WS_THICKFRAME` changes the frame, and a size
        // measured against the old frame left a strip of empty body under the
        // footer.
        outside_update(cx, || {
            lock_window_size();
            place_main_window(theme::scaled(theme::PANEL_W), theme::scaled(theme::PANEL_H));
        });
    }
    Ok(handle)
}

#[cfg(test)]
mod tests {
    // Rust 1.99 reports this import unused; kept for older toolchains.
    #[allow(unused_imports)]
    use gpui::AppContext as _;
    use gpui::{TestAppContext, VisualTestContext};
    use rapidcap_capture::{
        AppPaths, CaptureKind, CaptureState, PhysicalRegion, SavedCapture, Settings,
    };

    use super::*;
    use crate::controller::AppController;

    fn saved_path(view: &MainWindow) -> Option<PathBuf> {
        view.saved.as_ref().map(|saved| saved.path.clone())
    }

    #[test]
    fn primary_controls_have_stable_ids() {
        assert_eq!(
            CONTROL_IDS,
            [
                "capture-region",
                "capture-window",
                "record-video",
                CONTROL_IDS[3],
                CONTROL_IDS[4],
                "toggle-audio",
            ]
        );
    }

    #[test]
    fn active_recording_button_becomes_stop() {
        assert_eq!(
            recording_label(
                &CaptureState::Recording(CaptureKind::Video),
                CaptureKind::Video
            ),
            "Stop Video"
        );
        assert_eq!(
            recording_label(&CaptureState::Idle, CaptureKind::Gif),
            "GIF"
        );
    }

    #[test]
    fn only_the_card_that_opened_the_overlay_stays_lit() {
        const CARDS: [CaptureKind; 4] = [
            CaptureKind::RegionScreenshot,
            CaptureKind::ActiveWindowScreenshot,
            CaptureKind::Video,
            CaptureKind::Gif,
        ];

        for armed in CARDS {
            let state = CaptureState::Selecting(armed);
            for card in CARDS {
                assert_eq!(
                    card_dimmed(&state, card),
                    card != armed,
                    "selecting {armed:?} got {card:?} wrong"
                );
            }
        }

        // Nothing dims outside Selecting. A recording card is red, not faded,
        // and a countdown is the one moment the user is watching the panel.
        for state in [
            CaptureState::Idle,
            CaptureState::Countdown(CaptureKind::Gif, 3),
            CaptureState::Recording(CaptureKind::Video),
            CaptureState::Paused(CaptureKind::Video),
            CaptureState::Finalizing(CaptureKind::Gif),
        ] {
            for card in CARDS {
                assert!(!card_dimmed(&state, card), "{state:?} dimmed {card:?}");
            }
        }
    }

    #[test]
    fn arrows_walk_the_countdown_track_and_wrap() {
        let choices = AppController::COUNTDOWN_CHOICES;

        // Right from every slot, including off the end and back to the front.
        for pair in choices.windows(2) {
            assert_eq!(step_countdown(pair[0], 1), pair[1]);
            assert_eq!(step_countdown(pair[1], -1), pair[0]);
        }
        assert_eq!(step_countdown(choices[choices.len() - 1], 1), choices[0]);
        assert_eq!(step_countdown(choices[0], -1), choices[choices.len() - 1]);

        // A delay that is not on the track lights no slot, so the first press
        // has to put one back on rather than step from nowhere.
        assert_eq!(step_countdown(7, 1), choices[0]);
        assert_eq!(step_countdown(7, -1), choices[choices.len() - 1]);
    }

    #[test]
    fn no_state_renders_a_rust_debug_string() {
        // The regression this guards shipped for real: every non-idle state fell
        // through to `format!("{state:?}")`, so the panel read `Recording(Video)`.
        let region = PhysicalRegion {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        };
        let states = [
            CaptureState::Idle,
            CaptureState::Selecting(CaptureKind::RegionScreenshot),
            CaptureState::Countdown(CaptureKind::Video, 3),
            CaptureState::Recording(CaptureKind::Video),
            CaptureState::Paused(CaptureKind::Gif),
            CaptureState::Finalizing(CaptureKind::Video),
            CaptureState::Error(CaptureFailure::new("Recording", "disk full")),
        ];
        for state in states {
            for target in [None, Some(CaptureTarget::Region(region.clone()))] {
                let text = status_text(&state, target.as_ref());
                assert!(!text.is_empty(), "{state:?} produced an empty status");
                for debris in ['(', ')', '{', '}', '"'] {
                    assert!(
                        !text.contains(debris),
                        "{state:?} leaked debug syntax: {text}"
                    );
                }
            }
        }
    }

    #[test]
    fn armed_target_replaces_the_card_label() {
        let region = PhysicalRegion {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        };
        assert_eq!(region_label(None), "Region");
        assert_eq!(
            region_label(Some(&CaptureTarget::Region(region))),
            "1280 × 720"
        );
        assert_eq!(window_label(None), "Window");
    }

    #[gpui::test]
    fn a_clash_marks_only_the_card_that_lost_its_chord(cx: &mut TestAppContext) {
        let controller = cx.new(|_| {
            AppController::new(
                Settings::default(),
                AppPaths::from_roots("C:/Documents", "C:/Roaming", "C:/Local"),
            )
        });
        let window = cx.update(|cx| {
            let controller = controller.clone();
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| MainWindow::new(window, cx, controller))
            })
            .unwrap()
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();

        // Before the runtime reports, every chord is assumed to be ours.
        view.read_with(&cx, |view, cx| {
            assert!(view.shortcut(CaptureCommand::CaptureRegion, cx).registered);
        });

        controller.update(&mut cx, |controller, cx| {
            controller.set_unavailable_hotkeys(vec![CaptureCommand::CaptureRegion], cx);
        });

        view.read_with(&cx, |view, cx| {
            let lost = view.shortcut(CaptureCommand::CaptureRegion, cx);
            let kept = view.shortcut(CaptureCommand::ToggleVideo, cx);
            assert!(!lost.registered);
            assert!(kept.registered);
            // The chord still prints as the plain chord - the user needs to
            // know which key another app took. The amber and the glyph mark it.
            assert!(!lost.label.is_empty());
        });
    }

    #[gpui::test]
    fn escape_leaves_settings_before_it_leaves_the_app(cx: &mut TestAppContext) {
        let controller = cx.new(|_| {
            AppController::new(
                Settings::default(),
                AppPaths::from_roots("C:/Documents", "C:/Roaming", "C:/Local"),
            )
        });
        let window = cx.update(|cx| {
            let controller = controller.clone();
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| MainWindow::new(window, cx, controller))
            })
            .unwrap()
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        let focus = view.read_with(&cx, |view, _| view.focus_handle().clone());

        view.update_in(&mut cx, |view, window, cx| {
            view.show(Screen::Settings, window, cx)
        });
        assert_eq!(view.read_with(&cx, |view, _| view.screen), Screen::Settings);

        // Drawn, not just switched. Every panic GPUI has left in this codebase
        // - a second `hover` on one element, two siblings under one id - fires
        // at paint and nowhere else, so a settings screen nothing ever painted
        // would test green and crash on the first click.
        draw(&mut cx, &view, theme::SETTINGS_H);

        cx.update(|window, cx| focus.dispatch_action(&EscapeAction, window, cx));
        // Back to the panel, and nowhere near the tray: Escape on the settings
        // screen is a Back arrow, not the app's exit.
        assert_eq!(view.read_with(&cx, |view, _| view.screen), Screen::Panel);
        draw(&mut cx, &view, theme::PANEL_H);
    }

    #[gpui::test]
    fn the_gallery_is_a_screen_of_this_window_and_escape_backs_out_of_it(cx: &mut TestAppContext) {
        // A tempdir rather than the invented paths the other tests use: opening
        // the gallery reads a folder and creates its thumbnail cache, and those
        // are real directories on whatever machine runs this.
        let roots = tempfile::tempdir().unwrap();
        let controller = cx.new(|_| {
            AppController::new(
                Settings::default(),
                AppPaths::from_roots(roots.path(), roots.path(), roots.path()),
            )
        });
        let window = cx.update(|cx| {
            let controller = controller.clone();
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| MainWindow::new(window, cx, controller))
            })
            .unwrap()
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        let focus = view.read_with(&cx, |view, _| view.focus_handle().clone());

        // Through the action the footer chip fires, not through `show`: that is
        // the route a user takes, and it is the one that has to end up here
        // rather than in Explorer.
        view.update_in(&mut cx, |view, window, cx| {
            view.open_gallery(&GalleryAction, window, cx)
        });
        assert_eq!(view.read_with(&cx, |view, _| view.screen), Screen::Gallery);
        // At the gallery's own height, with its own titlebar: a Back arrow, the
        // folder button, and no mark.
        draw(&mut cx, &view, theme::GALLERY_H);

        cx.update(|window, cx| focus.dispatch_action(&EscapeAction, window, cx));
        assert_eq!(view.read_with(&cx, |view, _| view.screen), Screen::Panel);
        draw(&mut cx, &view, theme::PANEL_H);
    }

    #[test]
    fn a_trim_bites_the_middle_and_counts_characters_not_bytes() {
        let long = "Screen_2026-08-27_14-32-05_a7Kq.png";
        assert_eq!(middle_trim("short.png", 16, 8), "short.png");
        assert_eq!(middle_trim(long, 16, 8), "Screen_\u{2026}a7Kq.png");
        assert_eq!(middle_trim(long, 16, 8).chars().count(), 16);
        // Cyrillic: sixteen characters out, and never split through one - which
        // a byte count would do halfway into the seventh.
        let cyrillic =
            "\u{441}\u{43a}\u{440}\u{438}\u{43d}\u{448}\u{43e}\u{442}_2026_08_27_a7Kq.png";
        let trimmed = middle_trim(cyrillic, 16, 8);
        assert_eq!(trimmed.chars().count(), 16);
        assert!(trimmed.ends_with("a7Kq.png"));
        assert!(trimmed.starts_with("\u{441}\u{43a}\u{440}\u{438}\u{43d}\u{448}\u{43e}"));
    }

    fn draw(cx: &mut VisualTestContext, view: &Entity<MainWindow>, height: f32) {
        let view = view.clone();
        cx.draw(
            gpui::Point::default(),
            gpui::size(
                gpui::AvailableSpace::Definite(gpui::px(theme::PANEL_W)),
                gpui::AvailableSpace::Definite(gpui::px(height)),
            ),
            |_, _| view.into_any_element(),
        );
    }

    #[gpui::test]
    fn region_action_updates_controller(cx: &mut TestAppContext) {
        let controller = cx.new(|_| {
            AppController::new(
                Settings::default(),
                AppPaths::from_roots("C:/Documents", "C:/Roaming", "C:/Local"),
            )
        });
        let window = cx.update(|cx| {
            let controller = controller.clone();
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| MainWindow::new(window, cx, controller))
            })
            .unwrap()
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        let focus = view.read_with(&cx, |view, _| view.focus_handle().clone());

        cx.update(|window, cx| focus.dispatch_action(&RegionAction, window, cx));

        assert_eq!(
            controller.read_with(&cx, |controller, _| controller.state().clone()),
            CaptureState::Selecting(CaptureKind::RegionScreenshot)
        );
    }

    #[test]
    fn saved_chip_shows_the_filename() {
        // Joined rather than written out: a backslash separates components on
        // Windows and is an ordinary filename character everywhere else, so a
        // literal Windows path has no final component at all on macOS.
        let nested = Path::new("Documents")
            .join("RapidCap")
            .join("Screen_9EN.png");
        assert_eq!(saved_label(&nested), "Screen_9EN.png");
        assert_eq!(saved_label(Path::new("Screen_JI2.mp4")), "Screen_JI2.mp4");
        // No final component, so there is nothing to shorten to.
        assert_eq!(saved_label(Path::new("/")), "/");
    }

    #[test]
    fn a_timestamped_name_is_trimmed_from_the_middle() {
        // The process name and the extension identify the capture, so both ends
        // survive and the timestamp is what gives way.
        assert_eq!(
            saved_label(Path::new("Screen_2026-08-27_14-32-05_a7Kq.png")),
            "Screen_…a7Kq.png"
        );
        assert_eq!(
            saved_label(Path::new(
                "C:/Captures/2026-08/Microsoft.Photos_2026-08-27_14-32-05_a7Kq.png"
            )),
            "Microso…a7Kq.png"
        );
        assert_eq!(
            saved_label(Path::new("Screen_2026-08-27_14-32-05_a7Kq.png"))
                .chars()
                .count(),
            SAVED_LABEL_MAX
        );
    }

    #[test]
    fn a_recording_reports_its_length_and_size() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("Screen_2026-08-27_14-32-05_Zq3M.mp4");
        std::fs::write(&path, vec![0_u8; 13_002_342]).unwrap();

        assert_eq!(
            saved_summary(&SavedOutput {
                path,
                recorded: Some(Duration::from_secs(42)),
                copied: true,
            }),
            "00:42 · 12.4 MB"
        );
    }

    #[test]
    fn a_screenshot_reports_the_clipboard_instead() {
        let output = |copied| SavedOutput {
            path: PathBuf::from("C:/nowhere/Screen_2026-08-27_14-32-05_a7Kq.png"),
            recorded: None,
            copied,
        };
        assert_eq!(saved_summary(&output(true)), "Copied");
        // Nothing to stat and nothing on the clipboard, so the well says only
        // the one thing still known to be true.
        assert_eq!(saved_summary(&output(false)), "Saved");
    }

    #[test]
    fn a_recording_whose_file_vanished_still_reports_its_length() {
        assert_eq!(
            saved_summary(&SavedOutput {
                path: PathBuf::from("C:/nowhere/gone.mp4"),
                recorded: Some(Duration::from_secs(3727)),
                copied: false,
            }),
            "1:02:07"
        );
    }

    #[test]
    fn the_clock_pads_to_a_stable_width() {
        assert_eq!(clock(Duration::ZERO), "00:00");
        assert_eq!(clock(Duration::from_secs(9)), "00:09");
        assert_eq!(clock(Duration::from_secs(600)), "10:00");
        assert_eq!(clock(Duration::from_secs(3599)), "59:59");
        // The hour is the one field that may widen, because padding it would
        // make every short recording read like a long one.
        assert_eq!(clock(Duration::from_secs(3600)), "1:00:00");
    }

    #[test]
    fn file_sizes_read_the_way_explorer_writes_them() {
        assert_eq!(file_size(0), "0 B");
        assert_eq!(file_size(1023), "1023 B");
        assert_eq!(file_size(1024), "1.00 KB");
        assert_eq!(file_size(13_002_342), "12.4 MB");
        // Three digits throughout, so the decimals give way rather than the
        // number growing wider.
        assert_eq!(file_size(104_857_600), "100 MB");
        assert_eq!(file_size(3_221_225_472), "3.00 GB");
    }

    #[gpui::test]
    fn a_saved_capture_holds_the_chip_for_six_seconds(cx: &mut TestAppContext) {
        let controller = cx.new(|_| {
            AppController::new(
                Settings::default(),
                AppPaths::from_roots("C:/Documents", "C:/Roaming", "C:/Local"),
            )
        });
        let window = cx.update(|cx| {
            let controller = controller.clone();
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| MainWindow::new(window, cx, controller))
            })
            .unwrap()
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        assert_eq!(view.read_with(&cx, |view, _| saved_path(view)), None);

        let path = PathBuf::from("C:/Documents/RapidCap/Screen_9EN.png");
        controller.update(&mut cx, |controller, cx| {
            controller.finish_screenshot(
                Ok(SavedCapture {
                    path: path.clone(),
                    rgba: Vec::new(),
                    width: 1,
                    height: 1,
                }),
                true,
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |view, _| saved_path(view)),
            Some(path.clone()),
            "a save left no chip behind"
        );

        // The six seconds are up, but the chip has to outlive them by its own
        // fade or there is nothing on screen to fade.
        cx.executor()
            .advance_clock(SAVED_CHIP + Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |view, _| (
                saved_path(view),
                view.saved.as_ref().map(|saved| saved.expiring)
            )),
            (Some(path.clone()), Some(true)),
            "the chip vanished instead of fading"
        );

        cx.executor().advance_clock(motion::CHIP_FADE);
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |view, _| saved_path(view)),
            None,
            "the chip outlived its timer"
        );
    }
    /// The ids of every row a menu offers, in order, with a `*` on the ticked
    /// ones. Compact enough to assert the whole shape of the menu at once,
    /// which is the part that has to stay right as the list grows.
    fn rows(entries: &[menu::Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                menu::Entry::Header(label) => format!("[{label}]"),
                menu::Entry::Separator => "-".to_string(),
                menu::Entry::Empty(sentence) => format!("({sentence})"),
                menu::Entry::Item(item) if item.selected => format!("*{}", item.id),
                menu::Entry::Item(item) => item.id.to_string(),
            })
            .collect()
    }

    #[test]
    fn the_audio_menu_is_two_groups_with_a_tick_in_each() {
        let mut settings = Settings::default();
        settings.audio.enabled = true;
        settings.audio.microphone = Some("Headset".to_string());
        let found = Ok(vec!["Headset".to_string(), "Webcam".to_string()]);
        assert_eq!(
            rows(&audio_entries(&settings, Some(&found))),
            [
                "[System audio]",
                "audio-system-off",
                "*audio-system-on",
                "-",
                "[Microphone]",
                "audio-mic-off",
                "*audio-mic:Headset",
                "audio-mic:Webcam",
            ]
        );
    }

    #[test]
    fn a_microphone_that_is_no_longer_plugged_in_ticks_nothing() {
        let mut settings = Settings::default();
        settings.audio.microphone = Some("Headset".to_string());
        let found = Ok(vec!["Webcam".to_string()]);
        let entries = audio_entries(&settings, Some(&found));
        // Not corrected to Off, and not ticked onto whatever took its place:
        // the setting still says Headset, and the recorder is the only thing
        // that can tell the user it has gone.
        assert!(
            !rows(&entries)
                .iter()
                .any(|row| row.starts_with('*') && row.starts_with(&format!("*{AUDIO_MIC}"))),
            "no device row is ticked"
        );
        assert!(rows(&entries).contains(&"audio-mic-off".to_string()));
    }

    #[test]
    fn a_menu_with_no_devices_says_so_rather_than_showing_a_gap() {
        let settings = Settings::default();
        let empty = Ok(Vec::new());
        assert!(rows(&audio_entries(&settings, Some(&empty))).contains(&format!("({NO_DEVICES})")));
        // Before the first enumeration comes back there is no answer yet, which
        // is not the same as an answer of none.
        assert!(rows(&audio_entries(&settings, None)).contains(&format!("({LOOKING})")));
        let failed = Err("FFmpeg is missing".to_string());
        assert!(
            rows(&audio_entries(&settings, Some(&failed)))
                .contains(&"(FFmpeg is missing)".to_string())
        );
    }

    #[test]
    fn the_arrows_walk_past_the_headers_and_the_separator() {
        let settings = Settings::default();
        let found = Ok(vec!["Webcam".to_string()]);
        let entries = audio_entries(&settings, Some(&found));
        let walk: Vec<String> = std::iter::successors(menu::step(&entries, None, 1), |from| {
            menu::step(&entries, Some(*from), 1)
        })
        .take(4)
        .map(|index| rows(&entries)[index].trim_start_matches('*').to_string())
        .collect();
        assert_eq!(
            walk,
            [
                "audio-system-off",
                "audio-system-on",
                "audio-mic-off",
                "audio-mic:Webcam"
            ]
        );
    }

    #[test]
    fn choosing_a_row_writes_the_one_setting_it_names() {
        let mut settings = Settings::default();
        settings.audio.enabled = true;

        choose_audio(AUDIO_SYSTEM_OFF, &mut settings);
        assert!(!settings.audio.enabled);
        choose_audio(AUDIO_SYSTEM_ON, &mut settings);
        assert!(settings.audio.enabled);

        choose_audio(&format!("{AUDIO_MIC}Headset"), &mut settings);
        assert_eq!(settings.audio.microphone.as_deref(), Some("Headset"));
        // The microphone rows do not touch the system half, and vice versa:
        // both are recorded at once, so choosing one is not un-choosing the
        // other.
        assert!(settings.audio.enabled);
        choose_audio(AUDIO_MIC_OFF, &mut settings);
        assert_eq!(settings.audio.microphone, None);
        assert!(settings.audio.enabled);
    }

    #[gpui::test]
    fn the_audio_menu_opens_over_the_footer_and_escape_shuts_it(cx: &mut TestAppContext) {
        let controller = cx.new(|_| {
            AppController::new(
                Settings::default(),
                AppPaths::from_roots("C:/Documents", "C:/Roaming", "C:/Local"),
            )
        });
        let window = cx.update(|cx| {
            let controller = controller.clone();
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| MainWindow::new(window, cx, controller))
            })
            .unwrap()
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();

        view.update(&mut cx, |view, cx| {
            // Answered up front so the test never shells out to FFmpeg. What is
            // under test is the mount, not the enumeration.
            view.microphones = Some(Ok(vec!["Headset".to_string()]));
            view.toggle_audio_menu(cx);
        });
        // Opens on the row it is already set to rather than on nothing.
        assert!(view.read_with(&cx, |view, _| view.audio_menu.flatten().is_some()));
        // The real draw loop rather than the `draw` helper, which paints inside
        // an arena scope it then clears - a `deferred` child is flushed after
        // that scope closes, and reading it back panics on a cleared arena.
        // This is the only place the anchored surface is ever built, and every
        // GPUI panic this codebase has hit fires at paint and nowhere else.
        cx.run_until_parked();

        let focus = view.read_with(&cx, |view, _| view.focus_handle().clone());
        cx.update(|window, cx| focus.dispatch_action(&EscapeAction, window, cx));
        assert!(view.read_with(&cx, |view, _| view.audio_menu.is_none()));
        // And stops there. Escape on the panel with a menu down closes the menu,
        // not the app.
        assert_eq!(view.read_with(&cx, |view, _| view.screen), Screen::Panel);
        cx.run_until_parked();
    }

    #[test]
    fn the_chip_says_what_a_recording_would_pick_up() {
        assert_eq!(audio_sources(false, None).label, "No audio");
        assert!(!audio_sources(false, None).recording);
        assert_eq!(audio_sources(true, None).label, "System audio");
        assert_eq!(audio_sources(false, Some("Headset")).label, "Microphone");
        assert_eq!(audio_sources(true, Some("Headset")).label, "Audio + mic");
        // A microphone alone still records something, so the chip is on and the
        // icon is the one that means sound is being captured.
        assert!(audio_sources(false, Some("Headset")).recording);
        assert!(
            audio_sources(false, Some("Headset"))
                .aria
                .contains("Headset"),
            "the device name is what the label had to leave out"
        );
    }
}
