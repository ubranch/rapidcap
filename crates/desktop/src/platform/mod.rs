//! Everything the app needs from the OS that GPUI does not surface.
//!
//! The hotkeys, the tray and the event pump below are the same code on both
//! platforms - `global-hotkey` and `tray-icon` already carry their own backends,
//! so there is nothing here to split. Window manipulation is the opposite: it is
//! Win32 on Windows and AppKit on macOS with no shared shape at all, so it lives
//! in a sibling module per platform, each exporting the same names.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Context as _;
use async_channel::Receiver;
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use gpui::Global;
use rapidcap_capture::{CaptureCommand, CaptureKind, CaptureState, CaptureTarget};
use serde_json::{Value, json};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{
        IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
        accelerator::Accelerator,
    },
};

use crate::i18n::t;
use crate::tray::{self, TrayState};

#[cfg(windows)]
mod clicks;
#[cfg(target_os = "macos")]
mod macos;
pub mod window_rects;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use clicks::set_click_rings;
#[cfg(windows)]
pub(crate) use windows::{hide_window_later, on_window_thread, window_thread_flushed};

/// `WindowOptions::show` for a window `show_placed` will move. Windows opens
/// it hidden: placing it means `SetWindowPos`, which sends WM_SIZE/WM_MOVE
/// straight back into GPUI, and inside the App update that opened the window
/// GPUI cannot borrow the app ("RefCell already borrowed"). Hidden, it never
/// paints at GPUI's logical guess before it lands.
pub const OPEN_SHOWN: bool = !cfg!(windows);

/// Move `hwnd` to device pixels `x, y, width, height`. On Windows this runs
/// after the current App update and then shows the window (with focus when
/// `activate`); on macOS it places synchronously, as before.
pub fn show_placed(
    cx: &gpui::App,
    hwnd: isize,
    (x, y, width, height): (i32, i32, i32, i32),
    activate: bool,
) {
    #[cfg(windows)]
    cx.spawn(async move |cx| {
        // Whatever the window thread still holds - the panel re-minimized
        // after the freeze - lands first, so it cannot take activation back
        // from this window once it is shown.
        let flushed = windows::window_thread_flushed();
        let _ = cx
            .background_executor()
            .spawn(async move { flushed.recv() })
            .await;
        place_window(hwnd, x, y, width, height);
        windows::show_window(hwnd, activate);
    })
    .detach();
    #[cfg(not(windows))]
    {
        let _ = (cx, activate);
        place_window(hwnd, x, y, width, height);
    }
}

#[cfg(target_os = "macos")]
pub use macos::{
    SingleInstance, blur_behind, drag_main_window, exclude_from_capture, hide_main_window,
    hide_recording_frame, hide_windows_from_capture, lock_window_size, monitor_containing,
    monitor_under_cursor, move_to_trash, open_path, place_main_window, place_window,
    remember_main_window, resize_main_window, restore_windows_to_capture, reveal_path,
    set_panel_recordable, show_main_window, show_recording_frame, text_scale, tray_icon_size,
    virtual_screen, window_drag_grab, window_target_at,
};
#[cfg(windows)]
pub use windows::{
    SingleInstance, drag_file_out, drag_main_window, exclude_from_capture, hide_main_window,
    hide_recording_frame, lock_window_size, monitor_containing, monitor_under_cursor,
    move_to_trash, open_path, panel_handle, place_main_window, place_window, recall_region,
    remember_main_window, remembered_region, resize_main_window, reveal_path, set_no_activate,
    set_panel_recordable, show_main_window, show_recording_frame, text_scale, tray_icon_size,
    virtual_screen, window_drag_grab, window_under_cursor, work_area,
};

/// The window under the pointer. macOS has no pointer-window lookup yet.
#[cfg(target_os = "macos")]
pub fn window_under_cursor() -> anyhow::Result<CaptureTarget> {
    anyhow::bail!("window under pointer is not supported on macOS yet")
}

/// The Mac app drags files out natively; this GPUI build has no drag source.
#[cfg(target_os = "macos")]
pub fn drag_file_out(path: &Path) {
    tracing::warn!(path = %path.display(), "dragging a file out is not supported on macOS yet");
}

/// macOS keeps no display names here yet: Repeat area opens the overlay.
#[cfg(target_os = "macos")]
pub fn remembered_region(
    _region: &rapidcap_capture::PhysicalRegion,
) -> Option<rapidcap_capture::LastRegion> {
    None
}

#[cfg(target_os = "macos")]
pub fn recall_region(
    _last: &rapidcap_capture::LastRegion,
) -> Option<rapidcap_capture::PhysicalRegion> {
    None
}

/// What a no-overlay screenshot command captures, read at the moment it fires:
/// the whole display under the pointer, or the window under it.
pub fn pointer_target(command: CaptureCommand) -> anyhow::Result<CaptureTarget> {
    match command {
        CaptureCommand::CaptureWindowUnderPointer => window_under_cursor(),
        _ => Ok(CaptureTarget::Region(monitor_under_cursor()?.1)),
    }
}

/// How many captures the tray's Recent submenu lists.
const RECENT_LIMIT: usize = 5;
const MENU_RECENT: &str = "recent-";
const MENU_RECENT_EMPTY: &str = "recent-empty";

/// The captures the Recent submenu on screen was built from, by item index.
/// `MenuEvent` runs in a `'static` closure, so it reads them from here.
static RECENT: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Whether a left click on the tray icon stops the capture right now.
static TRAY_CLICK_STOPS: AtomicBool = AtomicBool::new(false);

/// The capture file the Recent item at `index` opens.
pub fn recent_capture(index: usize) -> Option<PathBuf> {
    RECENT.read().ok()?.get(index).cloned()
}

/// The newest captures under `root`, newest first: `root` and the `YYYY-MM`
/// folders directly under it, the same layout the library reads.
pub fn newest_captures(root: &Path, limit: usize) -> Vec<PathBuf> {
    let is_capture = |path: &Path| {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                ["png", "jpg", "jpeg", "mp4", "gif"]
                    .contains(&extension.to_ascii_lowercase().as_str())
            })
    };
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
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .into_iter()
        .chain(months)
        .filter(|entry| is_capture(&entry.path()))
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            metadata
                .is_file()
                .then_some((metadata.modified().ok()?, entry.path()))
        })
        .collect();
    files.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    files
        .into_iter()
        .take(limit)
        .map(|(_, path)| path)
        .collect()
}

const APP_ID: &str = "com.inspire.rapidcap";
const MENU_SHOW: &str = "show";
const MENU_OUTPUT: &str = "output";
const MENU_GALLERY: &str = "gallery";
const MENU_SETTINGS: &str = "settings";
const MENU_EXIT: &str = "exit";
const MENU_STATE: &str = "state";

/// The commands a tray item can dispatch, and the id its item carries.
///
/// A table rather than a `match`, because the lookup runs both ways: the menu
/// builder needs an id for a command, and `MenuEvent` - a `'static` closure
/// that never sees the app - needs the command back out of an id.
const MENU_COMMANDS: [(&str, CaptureCommand); 15] = [
    ("capture-region", CaptureCommand::CaptureRegion),
    ("capture-window", CaptureCommand::CaptureActiveWindow),
    ("record-video", CaptureCommand::ToggleVideo),
    ("record-gif", CaptureCommand::ToggleGif),
    ("toggle-pause", CaptureCommand::TogglePause),
    ("capture-display", CaptureCommand::CaptureDisplay),
    (
        "capture-window-under-pointer",
        CaptureCommand::CaptureWindowUnderPointer,
    ),
    ("repeat-area", CaptureCommand::RepeatArea),
    ("skip-countdown", CaptureCommand::SkipCountdown),
    ("restart-recording", CaptureCommand::Restart),
    ("discard-recording", CaptureCommand::Discard),
    ("stop-recording", CaptureCommand::Stop),
    ("copy-text", CaptureCommand::CopyText),
    ("pin-region", CaptureCommand::Pin),
    ("measure", CaptureCommand::Measure),
];

fn menu_id(command: CaptureCommand) -> &'static str {
    MENU_COMMANDS
        .iter()
        .find(|(_, candidate)| *candidate == command)
        .map(|(id, _)| *id)
        .expect("every menu command has an id")
}

fn menu_command(id: &str) -> Option<CaptureCommand> {
    MENU_COMMANDS
        .iter()
        .find(|(candidate, _)| *candidate == id)
        .map(|(_, command)| *command)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HotkeySpec {
    /// `None` is a command with no chord: never registered, menu shows none.
    chord: Option<(Modifiers, Code)>,
    command: CaptureCommand,
}

impl HotkeySpec {
    const fn new(modifiers: Modifiers, code: Code, command: CaptureCommand) -> Self {
        Self {
            chord: Some((modifiers, code)),
            command,
        }
    }

    const fn unbound(command: CaptureCommand) -> Self {
        Self {
            chord: None,
            command,
        }
    }

    /// Which command the chord fires. The settings screen lists the bindings
    /// and needs a name for each, and the command is the only thing that says
    /// which one this is.
    pub fn command(self) -> CaptureCommand {
        self.command
    }

    pub fn chord(self) -> Option<(Modifiers, Code)> {
        self.chord
    }

    fn hotkey(self) -> Option<HotKey> {
        self.chord
            .map(|(modifiers, code)| HotKey::new(Some(modifiers), code))
    }

    /// How the shortcut reads to a user: `Alt+E`, `Ctrl+Shift+G`.
    ///
    /// Derived from the spec rather than written out again, so the pill on a
    /// card cannot promise a key the app never registered.
    /// The shortcut as the platform writes it: `Ctrl+Shift+W` on Windows and
    /// `⇧⌘W` on macOS, where symbols in a fixed order and no separator are the
    /// convention and spelled-out modifier names look out of place.
    /// `None` for an unbound command.
    pub fn label(self) -> Option<String> {
        let (modifiers, code) = self.chord?;
        let mac = cfg!(target_os = "macos");
        let debug = format!("{code:?}");
        let key = debug.strip_prefix("Key").unwrap_or(&debug);
        let mut parts = Vec::with_capacity(4);
        // Control, option, shift, command - the Mac order, which is fixed.
        if modifiers.contains(Modifiers::CONTROL) {
            parts.push(if mac { "⌃" } else { "Ctrl" });
        }
        if mac && modifiers.contains(Modifiers::ALT) {
            parts.push("⌥");
        }
        if modifiers.contains(Modifiers::SHIFT) {
            parts.push(if mac { "⇧" } else { "Shift" });
        }
        if modifiers.contains(Modifiers::SUPER) {
            parts.push(if mac { "⌘" } else { "Win" });
        }
        if !mac && modifiers.contains(Modifiers::ALT) {
            parts.push("Alt");
        }
        parts.push(key);
        Some(parts.join(if mac { "" } else { "+" }))
    }
}

/// The shortcut a control should print, or `None` for a command nobody bound.
pub fn shortcut_label(command: CaptureCommand) -> Option<String> {
    hotkey_specs()
        .into_iter()
        .find(|spec| spec.command == command)
        .and_then(HotkeySpec::label)
}

/// How many commands carry a global shortcut. macOS has no pointer-window
/// lookup, so it binds no "window under pointer" chord, and its GPUI build
/// has no Copy text or Pin.
#[cfg(not(target_os = "macos"))]
pub const HOTKEY_COUNT: usize = 13;
#[cfg(target_os = "macos")]
pub const HOTKEY_COUNT: usize = 9;

/// The default shortcuts, one per command.
///
/// Alt+Q and Alt+E are the two the user asked for by name, so they are the two
/// that ship, even though ShareX uses them too. `RegisterHotKey` is
/// first-come-first-served, so on a machine already running ShareX one of them
/// will lose the race and fail to register. Startup carries on without it - the
/// panel's buttons never needed the chord - and the command lands in
/// [`PlatformRuntime::unavailable_hotkeys`], which is what stops the panel from
/// printing a key that will never fire.
///
/// Region, window, video and GIF stay on primary+Shift+letter or the asked
/// Alt chords. Display, repeat area, pointer-window, restart and stop ship
/// unbound (a global Ctrl+Shift+R or F would steal browser shortcuts): their
/// old Alt+Shift+letter defaults fired whenever a user switched keyboard
/// layout (Alt+Shift) and typed. They can still be set in Settings.
///
/// "Primary" is Ctrl on Windows and Command on macOS. Ctrl+Shift+letter is not
/// a Mac chord - the keys a Mac user reaches for with those fingers are
/// Cmd+Shift - so that modifier follows the platform. Alt+Q and Alt+E stay
/// Option+Q and Option+E, because those two were asked for by key, not by role.
pub fn default_hotkey_specs() -> [HotkeySpec; HOTKEY_COUNT] {
    if let Some(resolved) = RESOLVED.read().ok().and_then(|resolved| *resolved) {
        return resolved;
    }
    [
        CaptureCommand::CaptureRegion,
        CaptureCommand::CaptureActiveWindow,
        CaptureCommand::ToggleVideo,
        CaptureCommand::ToggleGif,
        CaptureCommand::TogglePause,
        CaptureCommand::CaptureDisplay,
        CaptureCommand::RepeatArea,
        #[cfg(not(target_os = "macos"))]
        CaptureCommand::CaptureWindowUnderPointer,
        CaptureCommand::Restart,
        CaptureCommand::Stop,
        #[cfg(not(target_os = "macos"))]
        CaptureCommand::CopyText,
        #[cfg(not(target_os = "macos"))]
        CaptureCommand::Pin,
        #[cfg(not(target_os = "macos"))]
        CaptureCommand::Measure,
    ]
    .map(|command| match default_chords(command).first() {
        Some(&(modifiers, code)) => HotkeySpec::new(modifiers, code, command),
        None => HotkeySpec::unbound(command),
    })
}

/// Every default chord a command may take, best first. At startup the first
/// one the OS accepts wins (see [`pick_default_chord`]). Windows leads with
/// Print Screen; Alt+PrintScreen is Windows' own window grab, so the window
/// command uses Ctrl+PrintScreen. The letter chords are the fallbacks for a
/// machine where ShareX or Snipping Tool already holds Print Screen.
pub fn default_chords(command: CaptureCommand) -> &'static [(Modifiers, Code)] {
    #[cfg(target_os = "macos")]
    const PRIMARY: Modifiers = Modifiers::SUPER;
    #[cfg(not(target_os = "macos"))]
    const PRIMARY: Modifiers = Modifiers::CONTROL;
    const CTRL_SHIFT: Modifiers = PRIMARY.union(Modifiers::SHIFT);
    #[cfg(not(target_os = "macos"))]
    const NONE: Modifiers = Modifiers::empty();
    #[cfg(not(target_os = "macos"))]
    match command {
        CaptureCommand::CaptureRegion => &[(NONE, Code::PrintScreen), (Modifiers::ALT, Code::KeyE)],
        CaptureCommand::CaptureActiveWindow => &[
            (Modifiers::CONTROL, Code::PrintScreen),
            (CTRL_SHIFT, Code::KeyW),
        ],
        CaptureCommand::ToggleVideo => &[
            (Modifiers::SHIFT, Code::PrintScreen),
            (Modifiers::ALT, Code::KeyQ),
        ],
        CaptureCommand::ToggleGif => &[(CTRL_SHIFT, Code::PrintScreen), (CTRL_SHIFT, Code::KeyG)],
        CaptureCommand::TogglePause => &[(CTRL_SHIFT, Code::KeyP)],
        _ => &[],
    }
    #[cfg(target_os = "macos")]
    match command {
        CaptureCommand::CaptureRegion => &[(Modifiers::ALT, Code::KeyE)],
        CaptureCommand::CaptureActiveWindow => &[(CTRL_SHIFT, Code::KeyW)],
        CaptureCommand::ToggleVideo => &[(Modifiers::ALT, Code::KeyQ)],
        CaptureCommand::ToggleGif => &[(CTRL_SHIFT, Code::KeyG)],
        CaptureCommand::TogglePause => &[(CTRL_SHIFT, Code::KeyP)],
        _ => &[],
    }
}

/// The first candidate `accepts`, or the first candidate when none is
/// accepted - the row then shows it refused and who holds it.
pub fn pick_default_chord(
    candidates: &[(Modifiers, Code)],
    mut accepts: impl FnMut((Modifiers, Code)) -> bool,
) -> Option<(Modifiers, Code)> {
    candidates
        .iter()
        .copied()
        .find(|&chord| accepts(chord))
        .or_else(|| candidates.first().copied())
}

/// The defaults after startup picked a fallback per command. `None` until then.
static RESOLVED: RwLock<Option<[HotkeySpec; HOTKEY_COUNT]>> = RwLock::new(None);

/// The saved settings, read at startup to claim chords with the OS.
static SAVED: RwLock<BTreeMap<String, String>> = RwLock::new(BTreeMap::new());

/// The chords in force: the defaults until a saved or recorded rebind lands.
static BOUND: RwLock<Option<[HotkeySpec; HOTKEY_COUNT]>> = RwLock::new(None);

/// The shortcuts as they are bound right now.
pub fn hotkey_specs() -> [HotkeySpec; HOTKEY_COUNT] {
    BOUND
        .read()
        .ok()
        .and_then(|bound| *bound)
        .unwrap_or_else(default_hotkey_specs)
}

fn set_hotkey_specs(specs: [HotkeySpec; HOTKEY_COUNT]) {
    if let Ok(mut bound) = BOUND.write() {
        *bound = Some(specs);
    }
}

/// Load the saved rebinds before [`PlatformRuntime::start`] registers them.
pub fn apply_saved_shortcuts(saved: &BTreeMap<String, String>) {
    if let Ok(mut slot) = SAVED.write() {
        *slot = saved.clone();
    }
    set_hotkey_specs(specs_from_saved(saved));
}

/// The choice `saved` holds for `command`: `Some(None)` is a deliberate
/// unbind. Garbage and missing entries are no choice.
fn saved_choice(
    saved: &BTreeMap<String, String>,
    command: CaptureCommand,
) -> Option<Option<(Modifiers, Code)>> {
    match saved.get(command_key(command))?.as_str() {
        UNBOUND => Some(None),
        chord => parse_chord(chord).map(Some),
    }
}

/// The defaults with every saved rebind laid over them, as if the OS
/// accepted every chord.
pub fn specs_from_saved(saved: &BTreeMap<String, String>) -> [HotkeySpec; HOTKEY_COUNT] {
    resolve_hotkeys(saved, |_, _| true)
}

/// Every command's chord. A saved choice wins, unless another saved choice
/// names the same chord: then neither counts as saved. Every other command
/// takes the first of its [`default_chords`] that no chord already placed
/// holds and `accepts` takes, or the first free one when `accepts` takes
/// none, or no chord when none is free. `accepts` sees only free chords.
pub fn resolve_hotkeys(
    saved: &BTreeMap<String, String>,
    mut accepts: impl FnMut(CaptureCommand, (Modifiers, Code)) -> bool,
) -> [HotkeySpec; HOTKEY_COUNT] {
    let mut specs = default_hotkey_specs().map(|spec| HotkeySpec::unbound(spec.command));
    let choices = specs.map(|spec| saved_choice(saved, spec.command));
    let mut kept = [false; HOTKEY_COUNT];
    for i in 0..specs.len() {
        let Some(choice) = choices[i] else {
            continue;
        };
        let shared =
            choice.is_some() && (0..choices.len()).any(|j| j != i && choices[j] == Some(choice));
        if !shared {
            specs[i].chord = choice;
            kept[i] = true;
        }
    }
    for i in 0..specs.len() {
        if kept[i] {
            continue;
        }
        let command = specs[i].command;
        let free: Vec<_> = default_chords(command)
            .iter()
            .copied()
            .filter(|&(m, c)| conflicting_command(&specs, command, m, c).is_none())
            .collect();
        specs[i].chord = pick_default_chord(&free, |chord| accepts(command, chord));
    }
    specs
}

/// What the settings file stores for a command the user left without a chord.
pub const UNBOUND: &str = "";

/// The settings key a command's rebind is saved under.
pub fn command_key(command: CaptureCommand) -> &'static str {
    match command {
        CaptureCommand::Cancel => "cancel",
        command => menu_id(command),
    }
}

/// A saved chord string back into its parts.
pub fn parse_chord(chord: &str) -> Option<(Modifiers, Code)> {
    let hotkey: HotKey = chord.parse().ok()?;
    Some((hotkey.mods, hotkey.key))
}

/// A chord as the settings file stores it: `control+shift+KeyR`.
pub fn chord_string(modifiers: Modifiers, code: Code) -> String {
    HotKey::new(Some(modifiers), code).into_string()
}

/// The other command already on this chord, if any.
pub fn conflicting_command(
    specs: &[HotkeySpec],
    command: CaptureCommand,
    modifiers: Modifiers,
    code: Code,
) -> Option<CaptureCommand> {
    specs
        .iter()
        .find(|spec| spec.command != command && spec.chord == Some((modifiers, code)))
        .map(|spec| spec.command)
}

/// Whether `command`'s chord should be held with the OS in `state`.
///
/// Pause, restart and stop only mean something while a recording runs, so
/// their chords are registered then and released otherwise: an idle RapidCap
/// must not take Ctrl+Shift+P from the browser or the editor.
pub fn hotkey_live_in(command: CaptureCommand, state: &CaptureState) -> bool {
    match command {
        CaptureCommand::TogglePause | CaptureCommand::Restart | CaptureCommand::Stop => {
            matches!(
                state,
                CaptureState::Recording(_) | CaptureState::Paused(_) | CaptureState::Countdown(..)
            )
        }
        _ => true,
    }
}

/// The chords to hold with the OS in `state`: bound and live.
fn wanted_hotkeys(specs: &[HotkeySpec], state: &CaptureState) -> Vec<(CaptureCommand, HotKey)> {
    specs
        .iter()
        .filter(|spec| hotkey_live_in(spec.command, state))
        .filter_map(|spec| Some((spec.command, spec.hotkey()?)))
        .collect()
}

/// A key press in the recorder as a global chord, or `None` when it cannot
/// be one. A chord needs Ctrl, Alt or Win; Shift alone would swallow capital
/// letters everywhere. F-keys and Print Screen stand alone.
pub fn chord_from_keystroke(keystroke: &gpui::Keystroke) -> Option<(Modifiers, Code)> {
    let modifiers = global_modifiers(&keystroke.modifiers);
    let key = keystroke.key.as_str();
    if matches!(key, "shift" | "control" | "alt" | "platform" | "function") {
        return None;
    }
    let code = parse_chord(key)?.1;
    let standalone = matches!(
        code,
        Code::F1
            | Code::F2
            | Code::F3
            | Code::F4
            | Code::F5
            | Code::F6
            | Code::F7
            | Code::F8
            | Code::F9
            | Code::F10
            | Code::F11
            | Code::F12
            | Code::F13
            | Code::F14
            | Code::F15
            | Code::F16
            | Code::F17
            | Code::F18
            | Code::F19
            | Code::F20
            | Code::F21
            | Code::F22
            | Code::F23
            | Code::F24
            | Code::PrintScreen
    );
    let held = modifiers.intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER);
    (held || standalone).then_some((modifiers, code))
}

/// Print Screen with the modifiers held now. GPUI never sees a Print Screen
/// key-down, so the recorder offers it as a button instead.
pub fn print_screen_chord(held: &gpui::Modifiers) -> (Modifiers, Code) {
    (global_modifiers(held), Code::PrintScreen)
}

fn global_modifiers(held: &gpui::Modifiers) -> Modifiers {
    let mut modifiers = Modifiers::empty();
    if held.control {
        modifiers |= Modifiers::CONTROL;
    }
    if held.alt {
        modifiers |= Modifiers::ALT;
    }
    if held.shift {
        modifiers |= Modifiers::SHIFT;
    }
    if held.platform {
        modifiers |= Modifiers::SUPER;
    }
    modifiers
}

/// Whether Windows' "Print Screen opens Snipping Tool" setting holds `chord`.
/// It takes bare Print Screen only. `snipping_key` is the
/// `PrintScreenKeyForSnippingEnabled` value (`None` when absent; Windows 11
/// then treats it as on). A running process proves nothing about a chord, so
/// no other holder is named. Pure, so it is tested without a machine.
pub fn snipping_tool_holds_from(chord: (Modifiers, Code), snipping_key: Option<bool>) -> bool {
    chord == (Modifiers::empty(), Code::PrintScreen) && snipping_key != Some(false)
}

/// The Snipping Tool setting, read once and cached: the settings screen
/// re-renders often. Cleared whenever the refused list changes.
static SNIPPING_KEY: RwLock<Option<Option<bool>>> = RwLock::new(None);

/// Whether the Snipping Tool setting holds `chord`. Reads only: never
/// changes the registry.
pub fn snipping_tool_holds(chord: (Modifiers, Code)) -> bool {
    let cached = SNIPPING_KEY.read().ok().and_then(|key| *key);
    let key = cached.unwrap_or_else(|| {
        let key = snipping_key();
        if let Ok(mut slot) = SNIPPING_KEY.write() {
            *slot = Some(key);
        }
        key
    });
    snipping_tool_holds_from(chord, key)
}

fn forget_holder_facts() {
    if let Ok(mut slot) = SNIPPING_KEY.write() {
        *slot = None;
    }
}

#[cfg(windows)]
fn snipping_key() -> Option<bool> {
    use std::os::windows::process::CommandExt as _;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let value = Command::new("reg")
        .args([
            "query",
            r"HKCU\Control Panel\Keyboard",
            "/v",
            "PrintScreenKeyForSnippingEnabled",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).to_lowercase())
        .unwrap_or_default();
    if value.contains("0x1") {
        Some(true)
    } else if value.contains("0x0") {
        Some(false)
    } else {
        None
    }
}

#[cfg(not(windows))]
fn snipping_key() -> Option<bool> {
    Some(false)
}

pub fn probe_payload(output: impl AsRef<Path>) -> Value {
    json!({
        "app_id": APP_ID,
        "version": env!("CARGO_PKG_VERSION"),
        "output": output.as_ref(),
        "hotkeys": hotkey_specs().map(HotkeySpec::label)
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlatformEvent {
    Capture(CaptureCommand),
    Show,
    Gallery,
    Settings,
    OpenOutput,
    Exit,
    /// The Recent submenu item at this index, see [`recent_capture`].
    OpenRecent(usize),
}

/// One command the tray menu offers, and the words it offers it with.
///
/// The label is not the command's name. `ToggleVideo` reads "Record video" in
/// an idle menu and "Stop recording" in a recording one, and a menu that says
/// "Record video" over a running recording is describing the wrong half of a
/// toggle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MenuAction {
    command: CaptureCommand,
    label: &'static str,
}

impl MenuAction {
    const fn new(command: CaptureCommand, label: &'static str) -> Self {
        Self { command, label }
    }

    /// Stopping a recording means toggling the kind that is running. Sending
    /// `ToggleVideo` at a GIF is answered with `CommandError::Busy`, so the item
    /// has to carry the live kind rather than a fixed command.
    fn stop(kind: CaptureKind) -> Self {
        // Same words as the Mac status menu, which names the GIF it stops.
        match kind {
            CaptureKind::Gif => Self::new(CaptureCommand::ToggleGif, t("Stop GIF")),
            _ => Self::new(CaptureCommand::ToggleVideo, t("Stop recording")),
        }
    }
}

/// The capture commands the menu should offer in a state.
///
/// Only the ones `AppController::dispatch` would accept. An item that answers
/// `CommandError::Busy` is worse than no item at all: the user clicked
/// something RapidCap drew for them and nothing happened.
fn menu_actions(state: &CaptureState) -> Vec<MenuAction> {
    match state {
        // `dispatch` clears the error state before it reads the command, so a
        // failed capture offers everything an idle one does.
        // Copy text and Pin are Windows-only here: the Mac app does both
        // natively, and this GPUI build has no OCR or pin window.
        CaptureState::Idle | CaptureState::Error(_) => Vec::from([
            MenuAction::new(CaptureCommand::CaptureRegion, t("Screenshot area")),
            MenuAction::new(CaptureCommand::CaptureActiveWindow, t("Screenshot window")),
            MenuAction::new(CaptureCommand::CaptureDisplay, t("Screenshot display")),
            MenuAction::new(CaptureCommand::RepeatArea, t("Repeat area")),
            #[cfg(windows)]
            MenuAction::new(CaptureCommand::CopyText, t("Copy text")),
            #[cfg(windows)]
            MenuAction::new(CaptureCommand::Pin, t("Pin to screen")),
            #[cfg(windows)]
            MenuAction::new(CaptureCommand::Measure, t("Measure")),
            MenuAction::new(CaptureCommand::ToggleVideo, t("Record video")),
            MenuAction::new(CaptureCommand::ToggleGif, t("Record GIF")),
        ]),
        CaptureState::Recording(kind) => vec![
            MenuAction::stop(*kind),
            MenuAction::new(CaptureCommand::TogglePause, t("Pause")),
            MenuAction::new(CaptureCommand::Restart, t("Restart recording")),
            MenuAction::new(CaptureCommand::Discard, t("Delete recording")),
        ],
        CaptureState::Paused(kind) => vec![
            MenuAction::stop(*kind),
            MenuAction::new(CaptureCommand::TogglePause, t("Resume")),
            MenuAction::new(CaptureCommand::Restart, t("Restart recording")),
            MenuAction::new(CaptureCommand::Discard, t("Delete recording")),
        ],
        // Stop during a countdown cancels it.
        CaptureState::Countdown(_, _) => {
            vec![
                MenuAction::new(CaptureCommand::SkipCountdown, t("Start now")),
                MenuAction::new(CaptureCommand::Stop, t("Cancel countdown")),
            ]
        }
        // Selecting draws a full-screen overlay with the tray behind it, and
        // Finalizing accepts nothing at all.
        CaptureState::Selecting(_) | CaptureState::Finalizing(_) => Vec::new(),
    }
}

/// The chord a menu item prints beside its label.
///
/// Drawn text, not a binding. The hotkeys are global and fire whether the menu
/// is open or not, and nothing here runs `TranslateAccelerator` over the table
/// `muda` builds alongside the item.
fn menu_accelerator(command: CaptureCommand) -> Option<Accelerator> {
    hotkey_specs()
        .into_iter()
        .find(|spec| spec.command == command)
        .and_then(|spec| spec.chord)
        .map(|(modifiers, code)| Accelerator::new(Some(modifiers), code))
}

/// The whole tray menu for a capture state, with `recent` as the Recent
/// submenu, newest first.
///
/// Rebuilt rather than mutated: `muda` has no call that swaps a run of items,
/// and the state changes a handful of times per capture, not per frame.
fn tray_menu(state: &CaptureState, recent: &[PathBuf]) -> tray_icon::menu::Result<Menu> {
    // Disabled because it is a label, not a command. Greying it is what tells a
    // header apart from an item in a menu the OS draws.
    let header = MenuItem::with_id(
        MENU_STATE,
        TrayState::from_capture(state).status(state),
        false,
        None,
    );
    let actions: Vec<MenuItem> = menu_actions(state)
        .into_iter()
        .map(|action| {
            MenuItem::with_id(
                menu_id(action.command),
                action.label,
                true,
                menu_accelerator(action.command),
            )
        })
        .collect();
    let recent_items: Vec<MenuItem> = if recent.is_empty() {
        vec![MenuItem::with_id(
            MENU_RECENT_EMPTY,
            t("No captures yet"),
            false,
            None,
        )]
    } else {
        recent
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                MenuItem::with_id(format!("{MENU_RECENT}{index}"), name, true, None)
            })
            .collect()
    };
    let recent_refs: Vec<&dyn IsMenuItem> = recent_items
        .iter()
        .map(|item| item as &dyn IsMenuItem)
        .collect();
    let recent_menu = Submenu::with_items(t("Recent"), true, &recent_refs)?;
    let show = MenuItem::with_id(MENU_SHOW, t("Show RapidCap"), true, None);
    let gallery = MenuItem::with_id(MENU_GALLERY, t("Open library"), true, None);
    let output = MenuItem::with_id(MENU_OUTPUT, t("Open captures folder"), true, None);
    let settings = MenuItem::with_id(MENU_SETTINGS, t("Settings…"), true, None);
    let exit = MenuItem::with_id(MENU_EXIT, t("Quit RapidCap"), true, None);
    // One separator per gap. A single item cannot sit in a menu twice.
    let separators = [
        PredefinedMenuItem::separator(),
        PredefinedMenuItem::separator(),
        PredefinedMenuItem::separator(),
    ];

    let mut items: Vec<&dyn IsMenuItem> = vec![&header, &separators[0]];
    items.extend(actions.iter().map(|item| item as &dyn IsMenuItem));
    if !actions.is_empty() {
        items.push(&separators[1]);
    }
    items.extend([
        &recent_menu as &dyn IsMenuItem,
        &gallery,
        &output,
        &settings,
        &show,
        &separators[2],
        &exit,
    ]);
    Menu::with_items(&items)
}

pub struct PlatformRuntime {
    receiver: Receiver<PlatformEvent>,
    hotkeys: GlobalHotKeyManager,
    /// The chords held with the OS right now: bound and live in
    /// `hotkey_state` - see [`hotkey_live_in`].
    held: RefCell<Vec<(CaptureCommand, HotKey)>>,
    /// The chords `RegisterHotKey` refused, because some other running app
    /// claimed them first. Startup carries on without them - the panel's
    /// buttons do not need the chord - but the panel has to stop printing a
    /// key that will never fire. Kept so a refused chord is not retried on
    /// every state push.
    refused: RefCell<Vec<(CaptureCommand, HotKey)>>,
    /// The capture state the held chords were picked for.
    hotkey_state: RefCell<CaptureState>,
    tray: TrayIcon,
    tray_state: Cell<Option<TrayState>>,
    /// The state the menu on screen was built for. Its shape and its header
    /// both follow the whole `CaptureState`, not the five-way `TrayState` the
    /// icon uses, so the icon's guard cannot stand in for this one.
    menu_state: RefCell<CaptureState>,
    /// Where captures are saved, for the Recent submenu. `None` until main
    /// hands it over, and the submenu reads "No captures yet" until then.
    capture_root: RefCell<Option<PathBuf>>,
}

impl Global for PlatformRuntime {}

/// The icon, rasterised at whatever size this OS says it will draw it.
///
/// Built per state change rather than once at startup, so a DPI change is
/// picked up by the next repaint. A live `WM_DPICHANGED` re-raster would catch
/// it sooner, and is not worth a window procedure for a 32x32 square.
fn tray_icon(state: TrayState) -> anyhow::Result<Icon> {
    let size = tray_icon_size();
    Ok(Icon::from_rgba(tray::rgba(state, size), size, size)?)
}

impl PlatformRuntime {
    pub fn start() -> anyhow::Result<Self> {
        let (sender, receiver) = async_channel::unbounded();
        let manager = GlobalHotKeyManager::new().context("create global hotkey manager")?;

        let hotkey_sender = sender.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state() != HotKeyState::Pressed {
                return;
            }
            if let Some(spec) = hotkey_specs().into_iter().find(|spec| {
                spec.hotkey()
                    .is_some_and(|hotkey| hotkey.id() == event.id())
            }) {
                let _ = hotkey_sender.try_send(PlatformEvent::Capture(spec.command));
            }
        }));

        let menu = tray_menu(&CaptureState::Idle, &[])?;
        let menu_sender = sender.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let id = event.id().0.as_str();
            let event = match id {
                MENU_SHOW => Some(PlatformEvent::Show),
                MENU_OUTPUT => Some(PlatformEvent::OpenOutput),
                MENU_GALLERY => Some(PlatformEvent::Gallery),
                MENU_SETTINGS => Some(PlatformEvent::Settings),
                MENU_EXIT => Some(PlatformEvent::Exit),
                _ if id.starts_with(MENU_RECENT) => id[MENU_RECENT.len()..]
                    .parse()
                    .ok()
                    .map(PlatformEvent::OpenRecent),
                _ => menu_command(id).map(PlatformEvent::Capture),
            };
            if let Some(event) = event {
                let _ = menu_sender.try_send(event);
            }
        }));

        let tray_sender = sender;
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            ) {
                // While a capture runs the icon is the stop button.
                let event = if TRAY_CLICK_STOPS.load(Ordering::Relaxed) {
                    PlatformEvent::Capture(CaptureCommand::Stop)
                } else {
                    PlatformEvent::Show
                };
                let _ = tray_sender.try_send(event);
            }
        }));

        let tray = TrayIconBuilder::new()
            .with_tooltip("RapidCap")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_icon(tray_icon(TrayState::Idle)?)
            .build()?;

        let runtime = Self {
            receiver,
            hotkeys: manager,
            held: RefCell::new(Vec::new()),
            refused: RefCell::new(Vec::new()),
            hotkey_state: RefCell::new(CaptureState::Idle),
            tray,
            tray_state: Cell::new(Some(TrayState::Idle)),
            menu_state: RefCell::new(CaptureState::Idle),
            capture_root: RefCell::new(None),
        };
        runtime.resolve_defaults();
        runtime.sync_hotkeys();
        Ok(runtime)
    }

    pub fn receiver(&self) -> Receiver<PlatformEvent> {
        self.receiver.clone()
    }

    /// Resolve the defaults and the saved choices with the OS (see
    /// [`resolve_hotkeys`]). The defaults alone are only probed; the chords
    /// in force stay registered in `held`.
    fn resolve_defaults(&self) {
        let defaults = resolve_hotkeys(&BTreeMap::new(), |_, (modifiers, code)| {
            let hotkey = HotKey::new(Some(modifiers), code);
            let accepted = self.hotkeys.register(hotkey).is_ok();
            if accepted {
                let _ = self.hotkeys.unregister(hotkey);
            }
            accepted
        });
        if let Ok(mut slot) = RESOLVED.write() {
            *slot = Some(defaults);
        }
        let saved = SAVED.read().map(|saved| saved.clone()).unwrap_or_default();
        set_hotkey_specs(self.claim(&saved));
    }

    /// [`resolve_hotkeys`] against the OS. Each accepted chord stays held, so
    /// no other app takes it before `sync_hotkeys`.
    fn claim(&self, saved: &BTreeMap<String, String>) -> [HotkeySpec; HOTKEY_COUNT] {
        resolve_hotkeys(saved, |command, (modifiers, code)| {
            let hotkey = HotKey::new(Some(modifiers), code);
            let accepted = self.hotkeys.register(hotkey).is_ok();
            if accepted {
                self.held.borrow_mut().push((command, hotkey));
            }
            accepted
        })
    }

    /// The commands whose chord the OS refused, at startup or on a rebind.
    pub fn unavailable_hotkeys(&self) -> Vec<CaptureCommand> {
        self.refused
            .borrow()
            .iter()
            .map(|(command, _)| *command)
            .collect()
    }

    /// Hold exactly the chords [`wanted_hotkeys`] picks for the current
    /// state. Every release runs before any register, so two commands that
    /// swapped chords do not block each other. A refused chord is not
    /// retried until it stops being wanted. Returns whether the refused list
    /// changed.
    fn sync_hotkeys(&self) -> bool {
        let wanted = wanted_hotkeys(&hotkey_specs(), &self.hotkey_state.borrow());
        let mut held = self.held.borrow_mut();
        let mut refused = self.refused.borrow_mut();
        let before = refused.clone();
        held.retain(|entry| {
            let keep = wanted.contains(entry);
            if !keep {
                let _ = self.hotkeys.unregister(entry.1);
            }
            keep
        });
        refused.retain(|entry| wanted.contains(entry));
        for entry in wanted {
            if held.contains(&entry) || refused.contains(&entry) {
                continue;
            }
            match self.hotkeys.register(entry.1) {
                Ok(()) => held.push(entry),
                Err(error) => {
                    tracing::warn!(command = ?entry.0, %error, "global hotkey unavailable");
                    refused.push(entry);
                }
            }
        }
        let changed = *refused != before;
        if changed {
            forget_holder_facts();
        }
        changed
    }

    /// Push the current capture state onto the tray icon and its tooltip,
    /// and hold only the chords that state wants.
    ///
    /// Repainting the icon is a Win32 round trip, so the last painted state is
    /// remembered and an unchanged state is a no-op — this is called from a
    /// controller observer that also fires on target and settings changes.
    /// Returns whether the refused-chord list changed.
    pub fn show_capture_state(&self, state: &CaptureState) -> bool {
        let mut refused_changed = false;
        if *self.hotkey_state.borrow() != *state {
            self.hotkey_state.replace(state.clone());
            refused_changed = self.sync_hotkeys();
        }
        TRAY_CLICK_STOPS.store(TrayState::click_stops(state), Ordering::Relaxed);
        let next = TrayState::from_capture(state);
        if self.tray_state.get() != Some(next) {
            match tray_icon(next) {
                Ok(icon) => {
                    if let Err(error) = self.tray.set_icon(Some(icon)) {
                        tracing::warn!(%error, "update tray icon");
                    }
                    self.tray_state.set(Some(next));
                }
                Err(error) => tracing::warn!(%error, "build tray icon"),
            }
        }
        if *self.menu_state.borrow() != *state {
            self.rebuild_menu(state);
        }
        if let Err(error) = self.tray.set_tooltip(Some(next.tooltip(state))) {
            tracing::warn!(%error, "update tray tooltip");
        }
        refused_changed
    }

    /// Hand over the captures folder and fill the Recent submenu from it.
    pub fn set_capture_root(&self, root: PathBuf) {
        self.capture_root.replace(Some(root));
        let state = self.menu_state.borrow().clone();
        self.rebuild_menu(&state);
    }

    /// Build the menu for `state` with a fresh Recent list, and show it.
    fn rebuild_menu(&self, state: &CaptureState) {
        let recent = self
            .capture_root
            .borrow()
            .as_deref()
            .map(|root| newest_captures(root, RECENT_LIMIT))
            .unwrap_or_default();
        match tray_menu(state, &recent) {
            Ok(menu) => {
                self.tray.set_menu(Some(Box::new(menu)));
                self.menu_state.replace(state.clone());
                if let Ok(mut slot) = RECENT.write() {
                    *slot = recent;
                }
            }
            Err(error) => tracing::warn!(%error, "rebuild tray menu"),
        }
    }

    /// Move one command onto a new chord, or unbind it with `None`, now.
    /// Returns whether the OS refused nothing for it; a refusal still keeps
    /// the chord, so the row can say which app is in the way. A chord that is
    /// not live in the current state is kept and registers later.
    pub fn rebind(&self, command: CaptureCommand, chord: Option<(Modifiers, Code)>) -> bool {
        let mut specs = hotkey_specs();
        let Some(slot) = specs.iter_mut().find(|spec| spec.command == command) else {
            return false;
        };
        slot.chord = chord;
        set_hotkey_specs(specs);
        // A new choice retries the OS even for a chord it refused before:
        // the app holding it may have quit.
        self.refused
            .borrow_mut()
            .retain(|(refused, _)| *refused != command);
        forget_holder_facts();
        self.sync_hotkeys();
        // The menu prints the chords, so it is stale now whatever the state.
        let state = self.menu_state.borrow().clone();
        self.rebuild_menu(&state);
        !self.unavailable_hotkeys().contains(&command)
    }

    /// Release every chord, then pick the defaults from scratch, so a chord
    /// freed since startup goes back to the command it belongs to.
    fn reset(&self) -> Vec<CaptureCommand> {
        set_hotkey_specs(default_hotkey_specs().map(|spec| HotkeySpec::unbound(spec.command)));
        self.sync_hotkeys();
        let defaults = self.claim(&BTreeMap::new());
        if let Ok(mut slot) = RESOLVED.write() {
            *slot = Some(defaults);
        }
        set_hotkey_specs(defaults);
        self.sync_hotkeys();
        let state = self.menu_state.borrow().clone();
        self.rebuild_menu(&state);
        self.unavailable_hotkeys()
    }
}

/// Put every command back on its default chord. All live chords are
/// released before any default registers, so swapped chords do not block
/// each other. Returns the full refused list.
pub fn reset_hotkeys(cx: &gpui::App) -> Vec<CaptureCommand> {
    match cx.try_global::<PlatformRuntime>() {
        Some(runtime) => runtime.reset(),
        None => {
            set_hotkey_specs(default_hotkey_specs());
            Vec::new()
        }
    }
}

/// Rebind through the runtime when it is up. Without one - tests, or a
/// runtime that failed to start - only the table changes. `None` unbinds.
/// Returns whether the chord registered and the full refused list.
pub fn rebind_hotkey(
    cx: &gpui::App,
    command: CaptureCommand,
    chord: Option<(Modifiers, Code)>,
) -> (bool, Vec<CaptureCommand>) {
    if let Some(runtime) = cx.try_global::<PlatformRuntime>() {
        let registered = runtime.rebind(command, chord);
        return (registered, runtime.unavailable_hotkeys());
    }
    let mut specs = hotkey_specs();
    if let Some(slot) = specs.iter_mut().find(|spec| spec.command == command) {
        slot.chord = chord;
    }
    set_hotkey_specs(specs);
    (true, Vec::new())
}

#[cfg(test)]
mod tests {
    use rapidcap_capture::CaptureFailure;

    use super::*;

    #[test]
    fn stopping_from_the_tray_toggles_the_kind_that_is_running() {
        // A fixed "Stop recording" command would leave a GIF unstoppable from
        // the tray: `ToggleVideo` at a running GIF is answered `Busy`.
        assert!(
            CaptureState::Recording(CaptureKind::Gif)
                .stop(CaptureKind::Video)
                .is_err()
        );

        let gif = menu_actions(&CaptureState::Recording(CaptureKind::Gif));
        let video = menu_actions(&CaptureState::Paused(CaptureKind::Video));
        assert_eq!(gif.first().unwrap().command, CaptureCommand::ToggleGif);
        assert_eq!(video.first().unwrap().command, CaptureCommand::ToggleVideo);
        assert_eq!(gif.first().unwrap().label, "Stop GIF");
        assert_eq!(video.first().unwrap().label, "Stop recording");
    }

    #[test]
    fn the_menu_offers_nothing_a_state_would_reject() {
        for state in [
            CaptureState::Selecting(CaptureKind::Video),
            CaptureState::Finalizing(CaptureKind::Video),
        ] {
            assert!(
                menu_actions(&state).is_empty(),
                "{state:?} offered a command"
            );
        }

        let commands = |state| -> Vec<CaptureCommand> {
            menu_actions(&state)
                .into_iter()
                .map(|action| action.command)
                .collect()
        };
        // Nothing to pause when nothing is running, and no new capture to start
        // over one that is.
        assert!(!commands(CaptureState::Idle).contains(&CaptureCommand::TogglePause));
        // The Mac status menu offers a GIF beside the video; so does the tray.
        assert!(commands(CaptureState::Idle).contains(&CaptureCommand::ToggleGif));
        let recording = commands(CaptureState::Recording(CaptureKind::Video));
        assert!(!recording.contains(&CaptureCommand::CaptureRegion));
        assert!(!recording.contains(&CaptureCommand::CaptureActiveWindow));
        // A failed capture is cleared by `dispatch`, so it offers what idle does.
        assert_eq!(
            commands(CaptureState::Error(CaptureFailure::new(
                "Recording",
                "disk full"
            ))),
            commands(CaptureState::Idle)
        );
    }

    #[test]
    fn every_menu_command_id_round_trips() {
        // The event handler only ever sees the id string. An id that does not
        // map back is a menu item that silently does nothing when clicked.
        for (id, command) in MENU_COMMANDS {
            assert_eq!(menu_id(command), id);
            assert_eq!(menu_command(id), Some(command));
        }
        assert_eq!(menu_command(MENU_EXIT), None);
        assert_eq!(menu_command(MENU_STATE), None);
    }

    #[test]
    fn every_command_except_cancel_has_exactly_one_shortcut() {
        let specs = hotkey_specs();
        let mut commands: Vec<_> = specs.iter().map(|spec| spec.command).collect();
        commands.sort_by_key(|command| format!("{command:?}"));
        commands.dedup();
        assert_eq!(
            commands.len(),
            specs.len(),
            "two shortcuts fire the same command"
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn print_screen_leads_and_the_asked_letter_chords_are_the_fallbacks() {
        let ctrl_shift = Modifiers::CONTROL | Modifiers::SHIFT;
        let table = [
            (
                CaptureCommand::CaptureRegion,
                Modifiers::empty(),
                (Modifiers::ALT, Code::KeyE),
            ),
            (
                CaptureCommand::CaptureActiveWindow,
                Modifiers::CONTROL,
                (ctrl_shift, Code::KeyW),
            ),
            (
                CaptureCommand::ToggleVideo,
                Modifiers::SHIFT,
                (Modifiers::ALT, Code::KeyQ),
            ),
            (
                CaptureCommand::ToggleGif,
                ctrl_shift,
                (ctrl_shift, Code::KeyG),
            ),
        ];
        for (command, first, fallback) in table {
            assert_eq!(
                default_chords(command),
                &[(first, Code::PrintScreen), fallback],
                "{command:?}"
            );
        }
        // Alt+PrintScreen is Windows' own window grab: never a default.
        for spec in default_hotkey_specs() {
            assert!(!default_chords(spec.command).contains(&(Modifiers::ALT, Code::PrintScreen)));
        }
    }

    #[test]
    fn the_first_chord_the_os_accepts_wins() {
        let prtsc = (Modifiers::empty(), Code::PrintScreen);
        let alt_e = (Modifiers::ALT, Code::KeyE);
        let list = [prtsc, alt_e];
        assert_eq!(pick_default_chord(&list, |_| true), Some(prtsc));
        assert_eq!(
            pick_default_chord(&list, |chord| chord != prtsc),
            Some(alt_e)
        );
        // All refused: show the first one, refused, so the row names a holder.
        assert_eq!(pick_default_chord(&list, |_| false), Some(prtsc));
        assert_eq!(pick_default_chord(&[], |_| true), None);
    }

    #[test]
    fn only_the_snipping_setting_is_named_and_only_for_bare_print_screen() {
        let prtsc = (Modifiers::empty(), Code::PrintScreen);
        assert!(snipping_tool_holds_from(prtsc, Some(true)));
        assert!(
            snipping_tool_holds_from(prtsc, None),
            "absent value is on in Windows 11"
        );
        assert!(!snipping_tool_holds_from(prtsc, Some(false)));
        assert!(!snipping_tool_holds_from(
            (Modifiers::CONTROL, Code::PrintScreen),
            Some(true)
        ));
        assert!(!snipping_tool_holds_from(
            (Modifiers::ALT, Code::KeyE),
            Some(true)
        ));
    }

    #[test]
    fn a_bare_print_screen_chord_round_trips() {
        let (modifiers, code) = print_screen_chord(&gpui::Modifiers::default());
        assert_eq!(
            parse_chord(&chord_string(modifiers, code)),
            Some((modifiers, code))
        );
    }

    #[test]
    fn probe_payload_is_machine_readable() {
        let value = probe_payload("/captures");
        assert_eq!(value["app_id"], APP_ID);
        assert_eq!(value["output"], "/captures");
        assert_eq!(value["hotkeys"].as_array().unwrap().len(), HOTKEY_COUNT);
    }

    fn chord(source: &str) -> Option<(Modifiers, Code)> {
        chord_from_keystroke(&gpui::Keystroke::parse(source).unwrap())
    }

    #[test]
    fn a_recorded_chord_needs_a_real_modifier_unless_it_is_an_f_key() {
        assert_eq!(chord("alt-e"), Some((Modifiers::ALT, Code::KeyE)));
        assert_eq!(
            chord("ctrl-shift-r"),
            Some((Modifiers::CONTROL | Modifiers::SHIFT, Code::KeyR))
        );
        assert_eq!(chord("f9"), Some((Modifiers::empty(), Code::F9)));
        assert_eq!(chord("e"), None, "a bare letter would eat typing");
        assert_eq!(chord("shift-e"), None, "Shift alone types capitals");
    }

    #[test]
    fn saved_chords_round_trip_through_their_string() {
        let text = chord_string(Modifiers::CONTROL | Modifiers::SHIFT, Code::KeyR);
        assert_eq!(
            parse_chord(&text),
            Some((Modifiers::CONTROL | Modifiers::SHIFT, Code::KeyR))
        );
        assert_eq!(parse_chord("not a chord"), None);
    }

    #[test]
    fn a_chord_another_command_holds_is_a_conflict() {
        let specs = default_hotkey_specs();
        let (modifiers, code) = specs[0].chord.unwrap();
        assert_eq!(specs[0].command, CaptureCommand::CaptureRegion);
        assert_eq!(
            conflicting_command(&specs, CaptureCommand::ToggleGif, modifiers, code),
            Some(CaptureCommand::CaptureRegion)
        );
        assert_eq!(
            conflicting_command(&specs, CaptureCommand::CaptureRegion, modifiers, code),
            None,
            "a command does not clash with itself"
        );
    }

    #[test]
    fn saved_rebinds_apply_and_bad_ones_are_skipped() {
        let mut saved = BTreeMap::new();
        saved.insert("capture-region".into(), "control+shift+KeyR".into());
        saved.insert("record-video".into(), "garbage".into());
        // Onto the GIF chord: the saved chord wins, GIF takes its fallback.
        let gif = default_hotkey_specs()
            .into_iter()
            .find(|spec| spec.command == CaptureCommand::ToggleGif)
            .unwrap();
        saved.insert(
            "capture-window".into(),
            chord_string(gif.chord.unwrap().0, gif.chord.unwrap().1),
        );
        let specs = specs_from_saved(&saved);
        let defaults = default_hotkey_specs();
        assert_eq!(
            specs[0].chord,
            Some((Modifiers::CONTROL | Modifiers::SHIFT, Code::KeyR))
        );
        assert_eq!(specs[1].chord, gif.chord);
        assert_eq!(specs[2], defaults[2]);
        let gif_now = specs
            .iter()
            .find(|spec| spec.command == CaptureCommand::ToggleGif);
        assert_eq!(
            gif_now.and_then(|spec| spec.chord),
            default_chords(CaptureCommand::ToggleGif).get(1).copied()
        );
        assert_eq!(specs_from_saved(&BTreeMap::new()), defaults);
    }

    #[test]
    fn swapped_saved_chords_both_restore() {
        let defaults = default_hotkey_specs();
        let (a, b) = (defaults[0], defaults[1]);
        let ((am, ac), (bm, bc)) = (a.chord.unwrap(), b.chord.unwrap());
        let mut saved = BTreeMap::new();
        saved.insert(command_key(a.command).into(), chord_string(bm, bc));
        saved.insert(command_key(b.command).into(), chord_string(am, ac));
        let specs = specs_from_saved(&saved);
        assert_eq!(specs[0].chord, b.chord);
        assert_eq!(specs[1].chord, a.chord);
    }

    #[test]
    fn a_running_recording_offers_stop_pause_restart_and_delete() {
        let commands = |state| {
            menu_actions(&state)
                .into_iter()
                .map(|action| action.command)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            commands(CaptureState::Recording(CaptureKind::Gif)),
            [
                CaptureCommand::ToggleGif,
                CaptureCommand::TogglePause,
                CaptureCommand::Restart,
                CaptureCommand::Discard
            ]
        );
        assert_eq!(
            commands(CaptureState::Countdown(CaptureKind::Video, 3)),
            [CaptureCommand::SkipCountdown, CaptureCommand::Stop]
        );
        assert!(commands(CaptureState::Idle).contains(&CaptureCommand::CaptureDisplay));
        assert!(commands(CaptureState::Idle).contains(&CaptureCommand::RepeatArea));
    }

    #[test]
    fn the_new_commands_ship_unbound_with_save_keys() {
        let defaults = default_hotkey_specs();
        for command in [
            CaptureCommand::CaptureDisplay,
            CaptureCommand::RepeatArea,
            #[cfg(not(target_os = "macos"))]
            CaptureCommand::CaptureWindowUnderPointer,
            CaptureCommand::Restart,
            CaptureCommand::Stop,
        ] {
            let spec = defaults.iter().find(|spec| spec.command == command);
            assert_eq!(spec.map(|spec| spec.chord), Some(None), "{command:?}");
            assert!(!command_key(command).is_empty());
            assert_eq!(shortcut_label(command), None);
        }
        for spec in defaults {
            if let Some((modifiers, code)) = spec.chord {
                assert_eq!(
                    conflicting_command(&defaults, spec.command, modifiers, code),
                    None,
                    "{:?} shares a chord",
                    spec.command
                );
            }
        }
    }

    #[test]
    fn unbound_specs_are_never_registered() {
        let defaults = default_hotkey_specs();
        for state in [
            CaptureState::Idle,
            CaptureState::Recording(CaptureKind::Video),
        ] {
            let wanted = wanted_hotkeys(&defaults, &state);
            for (command, _) in &wanted {
                let spec = defaults.iter().find(|spec| spec.command == *command);
                assert!(spec.unwrap().chord.is_some(), "{command:?} has no chord");
            }
            assert!(
                !wanted
                    .iter()
                    .any(|(command, _)| *command == CaptureCommand::Stop)
            );
        }
    }

    #[test]
    fn old_settings_with_alt_shift_chords_still_load() {
        // A file saved before the new commands went unbound.
        let saved: BTreeMap<String, String> = serde_json::from_str(
            r#"{"capture-region":"alt+KeyE","capture-display":"alt+shift+KeyD",
                "stop-recording":"alt+shift+KeyS","toggle-pause":"garbage"}"#,
        )
        .unwrap();
        let specs = specs_from_saved(&saved);
        let chord = |command| {
            specs
                .iter()
                .find(|spec| spec.command == command)
                .and_then(|spec| spec.chord)
        };
        assert_eq!(
            chord(CaptureCommand::CaptureRegion),
            Some((Modifiers::ALT, Code::KeyE))
        );
        assert_eq!(
            chord(CaptureCommand::CaptureDisplay),
            Some((Modifiers::ALT | Modifiers::SHIFT, Code::KeyD))
        );
        assert_eq!(
            chord(CaptureCommand::Stop),
            Some((Modifiers::ALT | Modifiers::SHIFT, Code::KeyS))
        );
        assert_eq!(
            chord(CaptureCommand::TogglePause),
            default_chords(CaptureCommand::TogglePause).first().copied()
        );
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn a_saved_chord_moves_an_unsaved_default_to_its_fallback() {
        let region = default_chords(CaptureCommand::CaptureRegion);
        let (modifiers, code) = region[0];
        let saved = BTreeMap::from([(
            command_key(CaptureCommand::CaptureDisplay).to_string(),
            chord_string(modifiers, code),
        )]);
        let specs = specs_from_saved(&saved);
        let chord = |command| {
            specs
                .iter()
                .find(|spec| spec.command == command)
                .and_then(|spec| spec.chord)
        };
        assert_eq!(chord(CaptureCommand::CaptureDisplay), Some(region[0]));
        assert_eq!(chord(CaptureCommand::CaptureRegion), region.get(1).copied());
    }

    #[test]
    fn only_usable_saved_chords_count_as_saved() {
        let saved = BTreeMap::from([
            ("capture-region".to_string(), "garbage".to_string()),
            ("capture-display".to_string(), UNBOUND.to_string()),
            ("capture-window".to_string(), "control+KeyW".to_string()),
        ]);
        assert_eq!(saved_choice(&saved, CaptureCommand::CaptureRegion), None);
        assert_eq!(
            saved_choice(&saved, CaptureCommand::CaptureDisplay),
            Some(None)
        );
        assert_eq!(
            saved_choice(&saved, CaptureCommand::CaptureActiveWindow),
            Some(Some((Modifiers::CONTROL, Code::KeyW)))
        );
        assert_eq!(saved_choice(&saved, CaptureCommand::ToggleGif), None);
    }

    fn chord_of(specs: &[HotkeySpec], command: CaptureCommand) -> Option<(Modifiers, Code)> {
        specs
            .iter()
            .find(|spec| spec.command == command)
            .and_then(|spec| spec.chord)
    }

    #[test]
    fn a_fallback_never_takes_a_chord_another_command_saved() {
        let region = default_chords(CaptureCommand::CaptureRegion);
        let (modifiers, code) = region[0];
        let saved = BTreeMap::from([(
            command_key(CaptureCommand::CaptureDisplay).to_string(),
            chord_string(modifiers, code),
        )]);
        let specs = resolve_hotkeys(&saved, |command, chord| {
            assert!(
                !(command == CaptureCommand::CaptureRegion && chord == region[0]),
                "a saved chord is never offered to another command"
            );
            false
        });
        assert_eq!(
            chord_of(&specs, CaptureCommand::CaptureDisplay),
            Some(region[0])
        );
        assert_eq!(
            chord_of(&specs, CaptureCommand::CaptureRegion),
            region.get(1).copied()
        );
    }

    #[test]
    fn clashing_saved_chords_leave_both_commands_their_full_fallbacks() {
        let region = default_chords(CaptureCommand::CaptureRegion);
        let saved = BTreeMap::from([
            ("capture-region".to_string(), "F9".to_string()),
            ("capture-display".to_string(), "F9".to_string()),
        ]);
        let specs = resolve_hotkeys(&saved, |_, chord| chord != region[0]);
        assert_eq!(
            chord_of(&specs, CaptureCommand::CaptureRegion),
            Some(region.get(1).copied().unwrap_or(region[0]))
        );
        assert_eq!(
            chord_of(&specs, CaptureCommand::CaptureDisplay),
            default_chords(CaptureCommand::CaptureDisplay)
                .first()
                .copied()
        );
    }

    #[test]
    fn no_saved_choice_resolves_every_command_from_its_own_defaults() {
        let specs = resolve_hotkeys(&BTreeMap::new(), |_, _| false);
        for spec in specs {
            assert_eq!(spec.chord, default_chords(spec.command).first().copied());
        }
    }

    #[test]
    fn an_empty_saved_chord_unbinds_a_default() {
        let saved = BTreeMap::from([("capture-region".to_string(), UNBOUND.to_string())]);
        assert_eq!(specs_from_saved(&saved)[0].chord, None);
    }

    #[test]
    fn recording_controls_register_only_while_a_recording_runs() {
        let mut specs = default_hotkey_specs();
        for spec in &mut specs {
            if spec.chord.is_none() {
                spec.chord = Some((Modifiers::ALT | Modifiers::SHIFT, Code::F9));
            }
        }
        let gated = [
            CaptureCommand::TogglePause,
            CaptureCommand::Restart,
            CaptureCommand::Stop,
        ];
        let live = |state: CaptureState| -> Vec<CaptureCommand> {
            wanted_hotkeys(&specs, &state)
                .into_iter()
                .map(|(command, _)| command)
                .filter(|command| gated.contains(command))
                .collect()
        };
        for state in [
            CaptureState::Recording(CaptureKind::Video),
            CaptureState::Paused(CaptureKind::Gif),
            CaptureState::Countdown(CaptureKind::Video, 3),
        ] {
            assert_eq!(live(state.clone()), gated, "{state:?}");
        }
        for state in [
            CaptureState::Idle,
            CaptureState::Selecting(CaptureKind::Video),
            CaptureState::Finalizing(CaptureKind::Video),
            CaptureState::Error(CaptureFailure::new("Recording", "disk full")),
        ] {
            assert!(live(state.clone()).is_empty(), "{state:?}");
        }
        assert!(hotkey_live_in(
            CaptureCommand::CaptureRegion,
            &CaptureState::Idle
        ));
    }

    #[test]
    fn newest_captures_lists_month_folders_newest_first_and_skips_other_files() {
        let root = std::env::temp_dir().join(format!("rapidcap-recent-{}", std::process::id()));
        let month = root.join("2026-11");
        std::fs::create_dir_all(&month).unwrap();
        let names = ["a.png", "b.mp4", "c.gif", "d.png", "e.jpg", "f.png"];
        for name in names {
            std::fs::write(month.join(name), b"x").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        std::fs::write(month.join("notes.txt"), b"x").unwrap();
        let found = newest_captures(&root, RECENT_LIMIT);
        let found: Vec<_> = found
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(found, ["f.png", "e.jpg", "d.png", "c.gif", "b.mp4"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
