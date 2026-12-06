use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{Context, EventEmitter};
use rapidcap_capture::{
    AppPaths, CaptureCommand, CaptureEvent, CaptureFailure, CaptureKind, CaptureState,
    CaptureTarget, RecordingError, SavedCapture, SavedOutput, ScreenshotError, Settings,
    SettingsStore, StateError,
};

pub struct AppController {
    state: CaptureState,
    settings: Settings,
    paths: AppPaths,
    target: Option<CaptureTarget>,
    recorded: Duration,
    recording_since: Option<Instant>,
    /// The last failure, kept separately from `state`.
    ///
    /// `state` has to return to `Idle` so the next capture can start, but the
    /// message has to outlive that: clearing it on the next command meant the
    /// user's click dismissed a notice they had not read yet.
    error: Option<CaptureFailure>,
    /// The file of the last `OutputSaved`, which the panel's Saved chip shows.
    last_saved: Option<std::path::PathBuf>,
    /// The command Retry re-runs, when there is a failure to retry.
    ///
    /// Only the four that start a capture are recorded. Pause and Cancel cannot
    /// be the command a `finish_*` failure came from, and re-running one from
    /// the error bar would do something the user never asked for.
    last_command: Option<CaptureCommand>,
    /// Commands whose global chord another app already owned when RapidCap
    /// started. Empty until the platform runtime reports in, which happens
    /// after the panel opens.
    ///
    /// Here rather than on the panel because the settings screen shows the same
    /// clash on its own hotkey list, and two copies of one startup fact drift.
    unavailable_hotkeys: Vec<CaptureCommand>,
}

impl AppController {
    pub fn new(settings: Settings, paths: AppPaths) -> Self {
        Self {
            state: CaptureState::Idle,
            settings,
            paths,
            target: None,
            recorded: Duration::ZERO,
            recording_since: None,
            error: None,
            last_saved: None,
            last_command: None,
            unavailable_hotkeys: Vec::new(),
        }
    }

    pub fn state(&self) -> &CaptureState {
        &self.state
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Told once at startup, after the platform runtime has tried to register
    /// every chord. Before that every chord is assumed to have landed, which is
    /// the truth on a machine with nothing else bound.
    pub fn set_unavailable_hotkeys(
        &mut self,
        commands: Vec<CaptureCommand>,
        cx: &mut Context<Self>,
    ) {
        self.unavailable_hotkeys = commands;
        cx.notify();
    }

    /// Whether the OS handed this command's chord over.
    pub fn hotkey_registered(&self, command: CaptureCommand) -> bool {
        !self.unavailable_hotkeys.contains(&command)
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn target(&self) -> Option<&CaptureTarget> {
        self.target.as_ref()
    }

    pub fn recording_elapsed(&self) -> Duration {
        self.recorded
            + self
                .recording_since
                .map(|started| started.elapsed())
                .unwrap_or_default()
    }

    pub fn set_target(&mut self, target: CaptureTarget, cx: &mut Context<Self>) {
        match self.state {
            CaptureState::Selecting(kind @ (CaptureKind::Video | CaptureKind::Gif)) => {
                self.state = CaptureState::Countdown(kind, self.settings.countdown_seconds);
            }
            // A delayed still waits the same way; Off keeps the instant grab.
            CaptureState::Selecting(
                kind @ (CaptureKind::RegionScreenshot | CaptureKind::ActiveWindowScreenshot),
            ) if self.settings.screenshot.countdown_seconds > 0 => {
                self.state =
                    CaptureState::Countdown(kind, self.settings.screenshot.countdown_seconds);
            }
            // The shot is handed off: Esc or a hotkey must not start a second
            // capture that the first `finish_screenshot` would reset to Idle.
            CaptureState::Selecting(kind) => self.state = CaptureState::Finalizing(kind),
            // A stale overlay clicked after the selection ended: emitting would
            // start a second capture.
            _ => return,
        }
        self.target = Some(target.clone());
        cx.emit(target);
        cx.notify();
    }

    pub fn begin_recording(&mut self, kind: CaptureKind, cx: &mut Context<Self>) {
        if matches!(self.state, CaptureState::Countdown(active, _) if active == kind) {
            self.state = CaptureState::Recording(kind);
            self.recorded = Duration::ZERO;
            self.recording_since = Some(Instant::now());
            cx.emit(CaptureEvent::StateChanged(self.state.clone()));
            cx.notify();
        }
    }

    /// A delayed still whose countdown ran out: the grab is under way.
    pub fn begin_still(&mut self, kind: CaptureKind, cx: &mut Context<Self>) {
        if matches!(self.state, CaptureState::Countdown(active, _) if active == kind) {
            self.state = CaptureState::Finalizing(kind);
            cx.emit(CaptureEvent::StateChanged(self.state.clone()));
            cx.notify();
        }
    }

    /// End of a Copy text or Pin capture, which saves no file.
    pub fn finish_quiet(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        self.target = None;
        match result {
            Ok(()) => {
                self.state = CaptureState::Idle;
                self.error = None;
                cx.emit(CaptureEvent::StateChanged(self.state.clone()));
            }
            Err(error) => {
                tracing::error!(%error, "extract failed");
                self.fail("Capture", error);
            }
        }
        cx.notify();
    }

    /// `copied` says whether the file also reached the clipboard. The write
    /// happens on the background thread that finished the recording, so its
    /// outcome has to be carried in - the controller cannot ask afterwards.
    pub fn finish_recording(
        &mut self,
        result: Result<PathBuf, RecordingError>,
        copied: bool,
        cx: &mut Context<Self>,
    ) {
        self.target = None;
        // Read before the reset: this is the only moment the finished length is
        // still known, and the status well is about to report it.
        let recorded = Some(self.recording_elapsed());
        self.recorded = Duration::ZERO;
        self.recording_since = None;
        match result {
            Ok(path) => {
                self.state = CaptureState::Idle;
                self.error = None;
                self.last_saved = Some(path.clone());
                cx.emit(CaptureEvent::OutputSaved(SavedOutput {
                    path,
                    recorded,
                    copied,
                }));
            }
            Err(error) => {
                tracing::error!(%error, "recording failed");
                self.fail("Recording", error);
            }
        }
        cx.notify();
    }

    pub fn finish_screenshot(
        &mut self,
        result: Result<SavedCapture, ScreenshotError>,
        copied: bool,
        cx: &mut Context<Self>,
    ) {
        self.target = None;
        match result {
            Ok(saved) => {
                self.state = CaptureState::Idle;
                self.error = None;
                self.last_saved = Some(saved.path.clone());
                cx.emit(CaptureEvent::OutputSaved(SavedOutput {
                    path: saved.path,
                    // A screenshot is an instant, so there is no duration to
                    // report and the well shows the clipboard result instead.
                    recorded: None,
                    copied,
                }));
            }
            Err(error) => {
                tracing::error!(%error, "screenshot failed");
                self.fail("Screenshot", error);
            }
        }
        cx.notify();
    }

    /// Countdown slots offered by the segmented control, in order.
    pub const COUNTDOWN_CHOICES: [u8; 4] = [0, 3, 5, 10];

    /// Change a setting, save the file and redraw - once, and only if the edit
    /// changed something.
    ///
    /// One mutator rather than a setter per key. The settings screen writes
    /// nine of them, and nine near-identical three-line methods here would be
    /// nine places for the `persist` call to go missing from.
    ///
    /// The comparison is what makes the guard general: `Settings` is `PartialEq`
    /// and small, so an edit that writes the value already there costs a clone
    /// and saves a disk write plus a repaint.
    /// A saved capture is in the Recycle Bin: tell whatever shows it.
    /// `trashed` is the path exactly as `last_saved` held it.
    pub fn forget_output(&mut self, trashed: std::path::PathBuf, cx: &mut Context<Self>) {
        if self.last_saved.as_ref() == Some(&trashed) {
            self.last_saved = None;
        }
        cx.emit(CaptureEvent::OutputTrashed(trashed));
    }

    pub fn last_saved(&self) -> Option<&std::path::Path> {
        self.last_saved.as_deref()
    }

    pub fn edit_settings(&mut self, edit: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        let mut next = self.settings.clone();
        edit(&mut next);
        if next == self.settings {
            return;
        }
        self.settings = next;
        self.persist_settings();
        cx.notify();
    }

    pub fn set_countdown(&mut self, seconds: u8, cx: &mut Context<Self>) {
        self.edit_settings(|settings| settings.countdown_seconds = seconds, cx);
    }

    /// Whether a screenshot also lands on the clipboard.
    ///
    /// Recordings are unaffected: they put a file reference there, not a
    /// bitmap, and this is the screenshot's setting.
    pub fn toggle_copy_to_clipboard(&mut self, cx: &mut Context<Self>) {
        self.edit_settings(
            |settings| {
                settings.screenshot.copy_to_clipboard = !settings.screenshot.copy_to_clipboard
            },
            cx,
        );
    }

    /// Whether Esc in the preview copies the capture before it closes.
    pub fn toggle_copy_on_esc(&mut self, cx: &mut Context<Self>) {
        self.edit_settings(
            |settings| settings.screenshot.copy_on_esc = !settings.screenshot.copy_on_esc,
            cx,
        );
    }

    /// Whether the panel gets out of the way while a recording runs.
    ///
    /// Off leaves it on screen and unrecordable rather than in the file; see
    /// the key's own documentation.
    pub fn toggle_hide_panel(&mut self, cx: &mut Context<Self>) {
        self.edit_settings(
            |settings| settings.hide_panel_while_capturing = !settings.hide_panel_while_capturing,
            cx,
        );
    }

    /// Mute or unmute the soundtrack on video recordings.
    ///
    /// Takes effect on the next recording, not the running one: FFmpeg's inputs
    /// are fixed at spawn, so a mid-capture change would need a restart and
    /// lose the take.
    pub fn toggle_audio(&mut self, cx: &mut Context<Self>) {
        self.edit_settings(
            |settings| settings.audio.enabled = !settings.audio.enabled,
            cx,
        );
    }

    /// Best effort: a settings file that cannot be written must not take the
    /// running app down with it, but it does belong in the log.
    fn persist_settings(&self) {
        if let Err(error) =
            SettingsStore::new(self.paths.settings_file.clone()).save(&self.settings)
        {
            tracing::warn!(%error, "persist settings");
        }
    }

    /// The summary is written here rather than sniffed out of the message
    /// downstream: this is the only place that knows which operation failed.
    fn fail(&mut self, operation: &str, error: impl std::fmt::Display) {
        let failure = CaptureFailure::new(operation, error);
        self.state = CaptureState::Error(failure.clone());
        self.error = Some(failure);
    }

    /// The last failure, until it is dismissed or a capture succeeds.
    pub fn error(&self) -> Option<&CaptureFailure> {
        self.error.as_ref()
    }

    /// The command the error bar offers as Retry, if there is one.
    ///
    /// A departure from the spec, which says Retry appears only when the failed
    /// command is idempotent: that is a property of the error, and deciding it
    /// would mean matching on message text. The command is what the code
    /// actually knows, so Retry is offered whenever the failure came from one
    /// that starts a capture. Pressing it on a failure that will fail again
    /// costs a click; guessing wrong from a substring costs a wrong button.
    pub fn retry_command(&self) -> Option<CaptureCommand> {
        self.error.as_ref().and(self.last_command)
    }

    /// Runs Retry, clearing the notice the button was attached to.
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        let Some(command) = self.retry_command() else {
            return;
        };
        self.dismiss_error(cx);
        if let Err(error) = self.dispatch(command, cx) {
            tracing::warn!(?error, ?command, "retry rejected");
        }
    }

    pub fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        if self.error.take().is_some() {
            cx.notify();
        }
    }

    pub fn dispatch(
        &mut self,
        command: CaptureCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), CommandError> {
        // Leaving the error state is how the next capture becomes possible, but
        // `self.error` deliberately survives — see the field comment.
        if matches!(self.state, CaptureState::Error(_)) {
            self.state = CaptureState::Idle;
        }
        // Stop, and Discard before anything is recorded, are spelled with the
        // commands the rest of the app already answers, so main and the menus
        // see one shape for "end this capture".
        let command = self.resolve(command);
        if matches!(
            command,
            CaptureCommand::CaptureRegion
                | CaptureCommand::CaptureActiveWindow
                | CaptureCommand::CaptureDisplay
                | CaptureCommand::RepeatArea
                | CaptureCommand::CaptureWindowUnderPointer
                | CaptureCommand::ToggleVideo
                | CaptureCommand::ToggleGif
                | CaptureCommand::CopyText
                | CaptureCommand::Pin
        ) {
            self.last_command = Some(command);
        }
        let previous = self.state.clone();
        let next = match command {
            CaptureCommand::CaptureRegion
            | CaptureCommand::CaptureDisplay
            | CaptureCommand::RepeatArea => self.start(CaptureKind::RegionScreenshot),
            CaptureCommand::CaptureActiveWindow | CaptureCommand::CaptureWindowUnderPointer => {
                self.start(CaptureKind::ActiveWindowScreenshot)
            }
            CaptureCommand::CopyText => self.start(CaptureKind::Text),
            CaptureCommand::Pin => self.start(CaptureKind::Pin),
            CaptureCommand::Measure => self.start(CaptureKind::Measure),
            CaptureCommand::ToggleVideo => self.toggle_recording(CaptureKind::Video),
            CaptureCommand::ToggleGif => self.toggle_recording(CaptureKind::Gif),
            CaptureCommand::TogglePause => self.toggle_pause(),
            // Main ends the wait; the state moves on when the session starts.
            CaptureCommand::SkipCountdown => match self.state {
                CaptureState::Countdown(..) => Ok(self.state.clone()),
                _ => Err(CommandError::Busy),
            },
            CaptureCommand::Cancel => self.state.clone().cancel().map_err(CommandError::from),
            CaptureCommand::Restart => match self.state {
                CaptureState::Recording(kind) | CaptureState::Paused(kind)
                    if self.target.is_some() =>
                {
                    Ok(CaptureState::Countdown(
                        kind,
                        self.settings.countdown_seconds,
                    ))
                }
                _ => Err(CommandError::Busy),
            },
            CaptureCommand::Discard => match self.state {
                CaptureState::Recording(_) | CaptureState::Paused(_) => Ok(CaptureState::Idle),
                _ => Err(CommandError::Busy),
            },
            // `resolve` never hands Stop through.
            CaptureCommand::Stop => Err(CommandError::Busy),
        }?;
        self.state = next;
        if matches!(command, CaptureCommand::Restart | CaptureCommand::Discard) {
            // The take is gone; its clock goes with it.
            self.recorded = Duration::ZERO;
            self.recording_since = None;
        }
        match (&previous, &self.state) {
            (CaptureState::Recording(_), CaptureState::Paused(_)) => {
                if let Some(started) = self.recording_since.take() {
                    self.recorded += started.elapsed();
                }
            }
            (CaptureState::Paused(_), CaptureState::Recording(_)) => {
                self.recording_since = Some(Instant::now());
            }
            _ => {}
        }
        // Keyed on the state rather than on the command: Escape is not the only
        // way back to `Idle`, and a region left over from an abandoned capture
        // would be inherited by the next one, which the user never drew it for.
        if self.state == CaptureState::Idle {
            self.target = None;
        }
        cx.emit(command);
        // A restart re-arms the same target: main starts the countdown and
        // the new session from this, exactly as it did for the first take.
        if command == CaptureCommand::Restart
            && let Some(target) = self.target.clone()
        {
            cx.emit(target);
        }
        cx.notify();
        Ok(())
    }

    /// The command `dispatch` actually runs for `command` in this state.
    fn resolve(&self, command: CaptureCommand) -> CaptureCommand {
        let toggle = |kind| match kind {
            CaptureKind::Gif => CaptureCommand::ToggleGif,
            CaptureKind::Video => CaptureCommand::ToggleVideo,
            // A delayed still has nothing to save: ending its wait cancels it.
            _ => CaptureCommand::Cancel,
        };
        match (command, &self.state) {
            (
                CaptureCommand::Stop,
                CaptureState::Countdown(kind, _)
                | CaptureState::Recording(kind)
                | CaptureState::Paused(kind),
            ) => toggle(*kind),
            (CaptureCommand::Discard, CaptureState::Countdown(kind, _)) => toggle(*kind),
            (CaptureCommand::Stop | CaptureCommand::Discard, CaptureState::Selecting(_)) => {
                CaptureCommand::Cancel
            }
            _ => command,
        }
    }

    fn start(&self, kind: CaptureKind) -> Result<CaptureState, CommandError> {
        self.state.clone().start(kind).map_err(CommandError::from)
    }

    fn toggle_recording(&self, kind: CaptureKind) -> Result<CaptureState, CommandError> {
        match self.state {
            CaptureState::Idle => self.start(kind),
            // Backing out covers the whole run-up, not just the countdown. The
            // panel stays on screen while the region is picked, so the button
            // that started the selection is visible and clickable throughout;
            // answering `Busy` to it left Escape as the only way out.
            CaptureState::Selecting(active) | CaptureState::Countdown(active, _)
                if active == kind =>
            {
                self.state.clone().cancel().map_err(CommandError::from)
            }
            CaptureState::Recording(active) | CaptureState::Paused(active) if active == kind => {
                self.state.clone().stop(kind).map_err(CommandError::from)
            }
            _ => Err(CommandError::Busy),
        }
    }

    fn toggle_pause(&self) -> Result<CaptureState, CommandError> {
        match self.state {
            CaptureState::Recording(kind) => {
                self.state.clone().pause(kind).map_err(CommandError::from)
            }
            CaptureState::Paused(kind) => {
                self.state.clone().resume(kind).map_err(CommandError::from)
            }
            _ => Err(CommandError::Busy),
        }
    }

    #[cfg(test)]
    fn set_state_for_test(&mut self, state: CaptureState) {
        self.state = state;
    }

    /// `RecordingError` wraps a private `String`, so a test cannot build one.
    #[cfg(test)]
    fn set_error_for_test(&mut self, detail: &str) {
        self.fail("Recording", detail);
    }
}

impl EventEmitter<CaptureCommand> for AppController {}
impl EventEmitter<CaptureTarget> for AppController {}
impl EventEmitter<CaptureEvent> for AppController {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandError {
    Busy,
    InvalidState,
}

impl From<StateError> for CommandError {
    fn from(error: StateError) -> Self {
        match error {
            StateError::Busy(_) => Self::Busy,
            StateError::InvalidTransition(_) => Self::InvalidState,
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext};
    use rapidcap_capture::{
        AppPaths, CaptureCommand, CaptureFailure, CaptureKind, CaptureState, Settings,
    };

    use super::*;

    fn paths() -> AppPaths {
        AppPaths::from_roots("C:/Documents", "C:/Roaming", "C:/Local")
    }

    #[gpui::test]
    fn capture_region_enters_selection(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::CaptureRegion, cx)
                .unwrap();
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Selecting(CaptureKind::RegionScreenshot)
        );
    }

    #[gpui::test]
    fn capture_is_rejected_while_finalizing(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, _| {
            controller.set_state_for_test(CaptureState::Finalizing(CaptureKind::Video));
        });
        let result = controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::ToggleGif, cx)
        });
        assert_eq!(result, Err(CommandError::Busy));
    }

    #[gpui::test]
    fn selected_target_is_retained(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        let target = rapidcap_capture::CaptureTarget::Region(rapidcap_capture::PhysicalRegion {
            x: -10,
            y: 20,
            width: 300,
            height: 200,
        });
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::CaptureRegion, cx)
                .unwrap();
            controller.set_target(target.clone(), cx)
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.target().cloned()),
            Some(target)
        );
    }

    #[gpui::test]
    fn stale_target_after_selection_is_ignored(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        let region = |width| {
            rapidcap_capture::CaptureTarget::Region(rapidcap_capture::PhysicalRegion {
                x: 0,
                y: 0,
                width,
                height: 480,
            })
        };
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::CaptureDisplay, cx)
                .unwrap();
            controller.set_target(region(640), cx);
            controller.set_target(region(320), cx);
            assert_eq!(controller.target(), Some(&region(640)));
        });
    }

    #[gpui::test]
    fn screenshot_target_blocks_cancel_and_new_capture(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::CaptureWindowUnderPointer, cx)
                .unwrap();
            controller.set_target(
                rapidcap_capture::CaptureTarget::Region(rapidcap_capture::PhysicalRegion {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                }),
                cx,
            );
            assert!(controller.dispatch(CaptureCommand::Cancel, cx).is_err());
            assert!(
                controller
                    .dispatch(CaptureCommand::CaptureRegion, cx)
                    .is_err()
            );
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Finalizing(CaptureKind::ActiveWindowScreenshot)
        );
    }

    #[gpui::test]
    fn video_selection_enters_configured_countdown(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::ToggleVideo, cx)
                .unwrap();
            controller.set_target(
                rapidcap_capture::CaptureTarget::Region(rapidcap_capture::PhysicalRegion {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                }),
                cx,
            );
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Countdown(CaptureKind::Video, 5)
        );
    }

    #[gpui::test]
    fn delayed_still_counts_down_and_stop_cancels(cx: &mut TestAppContext) {
        let mut settings = Settings::default();
        settings.screenshot.countdown_seconds = 3;
        let controller = cx.new(|_| AppController::new(settings, paths()));
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::CaptureRegion, cx)
                .unwrap();
            controller.set_target(
                rapidcap_capture::CaptureTarget::Region(rapidcap_capture::PhysicalRegion {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                }),
                cx,
            );
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Countdown(CaptureKind::RegionScreenshot, 3)
        );
        controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::Stop, cx).unwrap();
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Idle
        );
    }

    #[gpui::test]
    fn matching_recording_button_cancels_countdown(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::ToggleVideo, cx)
                .unwrap();
            controller.set_target(
                rapidcap_capture::CaptureTarget::Region(rapidcap_capture::PhysicalRegion {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                }),
                cx,
            );
            controller
                .dispatch(CaptureCommand::ToggleVideo, cx)
                .unwrap();
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Idle
        );
    }

    #[gpui::test]
    fn error_message_survives_the_next_command(cx: &mut TestAppContext) {
        // The bug this guards shipped: `dispatch` reset the error state, so the
        // very click the user made to read the message also threw it away.
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, _| {
            controller.set_error_for_test("disk full");
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller
                .error()
                .map(|failure| failure.summary.clone())),
            Some("Recording failed — disk full".to_string())
        );

        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::CaptureRegion, cx)
                .unwrap();
        });
        assert!(
            controller.read_with(cx, |controller, _| controller.error().is_some()),
            "starting a new capture must not silently drop an unread failure"
        );

        controller.update(cx, |controller, cx| controller.dismiss_error(cx));
        assert!(controller.read_with(cx, |controller, _| controller.error().is_none()));
    }

    #[gpui::test]
    fn a_successful_capture_clears_the_previous_error(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, _| {
            controller.set_error_for_test("disk full");
        });
        controller.update(cx, |controller, cx| {
            controller.finish_recording(Ok(PathBuf::from("C:/out.mp4")), true, cx);
        });
        assert!(
            controller.read_with(cx, |controller, _| controller.error().is_none()),
            "a capture that worked answers the question the error asked"
        );
    }

    #[gpui::test]
    fn retry_offers_the_capture_that_failed_and_never_cancel(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, _| {
            controller.set_error_for_test("disk full");
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.retry_command()),
            None,
            "nothing has been asked for yet, so there is nothing to run again"
        );

        controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::ToggleGif, cx).unwrap();
            // Backing out of the selection must not become the thing Retry runs.
            controller.dispatch(CaptureCommand::Cancel, cx).unwrap();
            controller.set_error_for_test("disk full");
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.retry_command()),
            Some(CaptureCommand::ToggleGif)
        );

        controller.update(cx, |controller, cx| controller.dismiss_error(cx));
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.retry_command()),
            None,
            "the button goes with the bar it sits on"
        );
    }

    #[gpui::test]
    fn the_same_recording_button_backs_out_of_its_own_selection(cx: &mut TestAppContext) {
        // The panel stays on screen while the region is being picked, so the
        // Video button is right there and clickable. It used to answer `Busy`:
        // the only way out of a selection you had just started was Escape.
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::ToggleVideo, cx)
                .unwrap();
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Selecting(CaptureKind::Video)
        );

        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::ToggleVideo, cx)
                .unwrap();
        });

        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Idle
        );
    }

    #[gpui::test]
    fn the_other_recording_button_still_refuses_a_live_selection(cx: &mut TestAppContext) {
        // Backing out is only for the button that started it. GIF must not
        // cancel a video selection out from under the user.
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::ToggleVideo, cx)
                .unwrap();
        });
        let result = controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::ToggleGif, cx)
        });
        assert_eq!(result, Err(CommandError::Busy));
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Selecting(CaptureKind::Video)
        );
    }

    #[gpui::test]
    fn backing_out_of_a_selection_drops_the_target(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::ToggleVideo, cx)
                .unwrap();
            controller.set_target(
                rapidcap_capture::CaptureTarget::Region(rapidcap_capture::PhysicalRegion {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                }),
                cx,
            );
            controller
                .dispatch(CaptureCommand::ToggleVideo, cx)
                .unwrap();
        });
        assert!(
            controller.read_with(cx, |controller, _| controller.target().is_none()),
            "a cancelled selection must not leave its region behind for the next capture"
        );
    }

    #[gpui::test]
    fn next_command_recovers_from_previous_error(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, _| {
            controller.set_state_for_test(CaptureState::Error(CaptureFailure::new(
                "Recording",
                "previous failure",
            )));
        });
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::CaptureRegion, cx)
                .unwrap();
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Selecting(CaptureKind::RegionScreenshot)
        );
    }

    fn recording(cx: &mut TestAppContext, kind: CaptureKind) -> gpui::Entity<AppController> {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, cx| {
            controller.set_state_for_test(CaptureState::Recording(kind));
            controller.target = Some(rapidcap_capture::CaptureTarget::Region(
                rapidcap_capture::PhysicalRegion {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                },
            ));
            cx.notify();
        });
        controller
    }

    #[gpui::test]
    fn restart_counts_down_again_on_the_same_target(cx: &mut TestAppContext) {
        let controller = recording(cx, CaptureKind::Gif);
        controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::Restart, cx).unwrap();
        });
        controller.read_with(cx, |controller, _| {
            assert_eq!(
                controller.state(),
                &CaptureState::Countdown(CaptureKind::Gif, Settings::default().countdown_seconds)
            );
            assert!(controller.target().is_some());
            assert_eq!(controller.recording_elapsed(), Duration::ZERO);
        });
    }

    #[gpui::test]
    fn discard_goes_idle_and_forgets_the_target(cx: &mut TestAppContext) {
        let controller = recording(cx, CaptureKind::Video);
        controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::Discard, cx).unwrap();
        });
        controller.read_with(cx, |controller, _| {
            assert_eq!(controller.state(), &CaptureState::Idle);
            assert!(controller.target().is_none());
        });
    }

    #[gpui::test]
    fn stop_finishes_the_running_kind_and_cancels_a_countdown(cx: &mut TestAppContext) {
        let controller = recording(cx, CaptureKind::Gif);
        controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::Stop, cx).unwrap();
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Finalizing(CaptureKind::Gif)
        );
        controller.update(cx, |controller, cx| {
            controller.set_state_for_test(CaptureState::Countdown(CaptureKind::Video, 5));
            controller.dispatch(CaptureCommand::Stop, cx).unwrap();
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Idle
        );
    }

    #[gpui::test]
    fn restart_and_discard_need_a_take(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        for command in [CaptureCommand::Restart, CaptureCommand::Discard] {
            let result = controller.update(cx, |controller, cx| controller.dispatch(command, cx));
            assert_eq!(result, Err(CommandError::Busy), "{command:?}");
        }
    }

    #[gpui::test]
    fn pointer_screenshots_start_a_screenshot_selection(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, cx| {
            controller
                .dispatch(CaptureCommand::CaptureDisplay, cx)
                .unwrap();
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Selecting(CaptureKind::RegionScreenshot)
        );
    }

    #[gpui::test]
    fn repeat_area_starts_a_screenshot_selection(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::RepeatArea, cx).unwrap();
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Selecting(CaptureKind::RegionScreenshot)
        );
    }

    #[gpui::test]
    fn skip_countdown_only_answers_a_countdown(cx: &mut TestAppContext) {
        let controller = cx.new(|_| AppController::new(Settings::default(), paths()));
        let idle = controller.update(cx, |controller, cx| {
            controller.dispatch(CaptureCommand::SkipCountdown, cx)
        });
        assert_eq!(idle, Err(CommandError::Busy));
        controller.update(cx, |controller, cx| {
            controller.set_state_for_test(CaptureState::Countdown(CaptureKind::Video, 5));
            controller
                .dispatch(CaptureCommand::SkipCountdown, cx)
                .unwrap();
        });
        assert_eq!(
            controller.read_with(cx, |controller, _| controller.state().clone()),
            CaptureState::Countdown(CaptureKind::Video, 5),
            "the session start, not the command, ends the countdown"
        );
    }
}
