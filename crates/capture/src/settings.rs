use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

use serde::{Deserialize, Serialize};
#[cfg(windows)]
use windows::{
    Win32::{
        Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW},
        System::Com::CoTaskMemFree,
        UI::Shell::{
            FOLDERID_Documents, FOLDERID_LocalAppData, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT,
            SHGetKnownFolderPath,
        },
    },
    core::{GUID, PCWSTR},
};

/// Version 2 added `last_region` and `screenshot.copy_on_esc`. Both default
/// when absent, so a version 1 file loads as is and is stamped 2 at load.
pub const SETTINGS_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub schema_version: u32,
    pub screenshot: ScreenshotSettings,
    pub video: VideoSettings,
    pub audio: AudioSettings,
    pub gif: GifSettings,
    pub countdown_seconds: u8,
    /// Whether the panel gets out of the way for the length of a recording.
    ///
    /// Off does not mean the panel lands in the file: it stays on screen and is
    /// marked unrecordable instead, the way the HUD and the region frame
    /// already are. Nobody wants their own recorder in the take; what this
    /// setting is really about is whether the window disappears from under
    /// their cursor.
    ///
    /// Absent from a settings file it reads as on, which is what the app did
    /// before the key existed.
    #[serde(default = "hide_panel_default")]
    pub hide_panel_while_capturing: bool,
    /// Whether a small card appears in the corner after a capture is saved.
    /// Absent reads as on.
    #[serde(default = "show_toast_default")]
    pub show_capture_toast: bool,
    /// Whether each mouse press draws a short ring into a video or GIF
    /// recording. Absent reads as off.
    #[serde(default)]
    pub show_clicks: bool,
    /// Rebound global shortcuts, keyed by command id (`capture-region`), each
    /// a `global-hotkey` chord string such as `control+shift+KeyR`. Only the
    /// commands moved off their default are stored; absent means defaults.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shortcuts: BTreeMap<String, String>,
    /// Hotkeys were stored here and never registered from here.
    ///
    /// The chords the app actually binds live in `hotkey_specs`, and the copy
    /// kept in this file had drifted far enough to name a different key for
    /// every command - it advertised Alt+Q for a region capture the app runs
    /// on Alt+E, and two Print Screen chords that were never bound at all.
    /// Settings that cannot be edited and are not obeyed are worse than no
    /// settings, so they are gone.
    ///
    /// The key is still accepted, because `deny_unknown_fields` would
    /// otherwise reject every settings file written before this and leave the
    /// app unable to start. Whatever it holds is read and dropped, and it is
    /// not written back, so the next save retires it for good.
    #[serde(default, skip_serializing)]
    pub hotkeys: Retired,
    /// The last rectangle picked in the region overlay, for "Repeat area".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_region: Option<LastRegion>,
}

/// A region rectangle tied to the display it was drawn on.
///
/// `display` is opaque per platform: the monitor device name on Windows
/// (`\\.\DISPLAY1`), the `CGDirectDisplayID` in decimal on macOS. `x` and `y`
/// are display-local physical pixels, so the rectangle survives a display
/// moving in the arrangement.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LastRegion {
    pub display: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// A settings key that is parsed and thrown away.
///
/// Deserializes from any shape at all, which is what a retired key needs:
/// the value on disk was written by a version that is no longer here to
/// agree about it.
///
/// Public only so `Settings { .., ..Default::default() }` keeps compiling
/// outside this crate; there is nothing here to read or set.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Retired;

impl<'de> Deserialize<'de> for Retired {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer).map(|_| Self)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            screenshot: ScreenshotSettings {
                png_to_jpeg_threshold_bytes: 2_097_152,
                jpeg_quality: 90,
                copy_to_clipboard: true,
                after: ScreenshotAfter::Copy,
                copy_on_esc: true,
                countdown_seconds: 0,
            },
            video: VideoSettings {
                fps: 30,
                bitrate: 3_000_000,
                preset: "p7".into(),
                tune: "hq".into(),
            },
            audio: AudioSettings {
                enabled: true,
                microphone: None,
                bitrate: 128_000,
                channels: 2,
            },
            gif: GifSettings {
                fps: 15,
                palette_stats_mode: "full".into(),
                dither: "sierra2_4a".into(),
            },
            countdown_seconds: 5,
            hide_panel_while_capturing: true,
            show_capture_toast: true,
            show_clicks: false,
            shortcuts: BTreeMap::new(),
            hotkeys: Retired,
            last_region: None,
        }
    }
}

/// `palettegen`'s `stats_mode`, in FFmpeg's spelling.
///
/// `full` and `diff` produce one palette for the whole recording and buffer
/// every frame to do it; `single` gives each frame its own and streams.
pub const PALETTE_STATS_MODES: [&str; 3] = ["full", "diff", "single"];

/// `paletteuse`'s `dither`, in FFmpeg's spelling.
///
/// The error-diffusion kernels FFmpeg has shipped since 2.6, so a settings file
/// written here loads against whatever build the machine has. `bayer` is the
/// ordered one, and `none` is the flat quantiser.
pub const DITHERS: [&str; 6] = [
    "sierra2_4a",
    "sierra2",
    "floyd_steinberg",
    "heckbert",
    "bayer",
    "none",
];

impl Settings {
    /// Lift an older file to the current schema. Version 1 only lacks keys
    /// that default, so the stamp is all that changes.
    pub fn migrate(&mut self) {
        if self.schema_version == 1 {
            self.schema_version = SETTINGS_SCHEMA_VERSION;
        }
    }

    fn validate(&self) -> Result<(), SettingsError> {
        if self.schema_version != SETTINGS_SCHEMA_VERSION {
            return Err(SettingsError::Invalid(format!(
                "unsupported settings schema {}",
                self.schema_version
            )));
        }
        if !(1..=100).contains(&self.screenshot.jpeg_quality)
            || self.video.fps == 0
            || self.gif.fps == 0
        {
            return Err(SettingsError::Invalid(
                "settings contain zero or out-of-range values".into(),
            ));
        }
        // FFmpeg is handed `-b:v {bitrate / 1000}k`, so anything under 1000
        // truncates to `0k` and the encoder picks its own rate - the setting
        // reads as if it applied and did not. Zero channels produces `-ac 0`,
        // and an empty preset produces `-preset` followed by the next flag,
        // which FFmpeg then reads as the preset name. All three fail at spawn,
        // which is the moment the take is lost, so they fail at load instead.
        if self.video.bitrate < 1000 || self.audio.bitrate < 1000 {
            return Err(SettingsError::Invalid(
                "bitrates are given in bits per second and must be at least 1000".into(),
            ));
        }
        if self.audio.channels == 0 {
            return Err(SettingsError::Invalid(
                "a recording needs at least one audio channel".into(),
            ));
        }
        if self.video.preset.trim().is_empty() || self.video.tune.trim().is_empty() {
            return Err(SettingsError::Invalid(
                "encoder preset and tune must be named".into(),
            ));
        }
        // Both go straight into a filtergraph. A name FFmpeg does not know
        // fails the graph at spawn, which is the moment a take is lost, so an
        // unknown one is rejected at load like the encoder settings above.
        if !PALETTE_STATS_MODES.contains(&self.gif.palette_stats_mode.as_str()) {
            return Err(SettingsError::Invalid(format!(
                "gif.palette_stats_mode must be one of {}",
                PALETTE_STATS_MODES.join(", ")
            )));
        }
        if !DITHERS.contains(&self.gif.dither.as_str()) {
            return Err(SettingsError::Invalid(format!(
                "gif.dither must be one of {}",
                DITHERS.join(", ")
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct SettingsStore {
    file: PathBuf,
}

impl SettingsStore {
    pub fn new(file: PathBuf) -> Self {
        Self { file }
    }

    pub fn load(&self) -> Result<Settings, SettingsError> {
        if !self.file.exists() {
            let settings = Settings::default();
            self.save(&settings)?;
            return Ok(settings);
        }
        let raw = fs::read(&self.file).map_err(SettingsError::io)?;
        let mut settings: Settings = serde_json::from_slice(&raw)
            .map_err(|error| SettingsError::Invalid(error.to_string()))?;
        settings.migrate();
        settings.validate()?;
        Ok(settings)
    }

    pub fn save(&self, settings: &Settings) -> Result<(), SettingsError> {
        settings.validate()?;
        let bytes = serde_json::to_vec_pretty(settings)
            .map_err(|error| SettingsError::Invalid(error.to_string()))?;
        let temp = self.file.with_extension("json.part");
        write_atomic(&temp, &self.file, &bytes).map_err(SettingsError::io)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SettingsError {
    Io(String),
    Invalid(String),
}

impl SettingsError {
    fn io(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl fmt::Display for SettingsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "settings I/O failed: {message}"),
            Self::Invalid(message) => write!(formatter, "settings invalid: {message}"),
        }
    }
}

impl std::error::Error for SettingsError {}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotSettings {
    pub png_to_jpeg_threshold_bytes: usize,
    pub jpeg_quality: u8,
    /// Whether a screenshot is put on the clipboard as well as saved.
    ///
    /// Screenshots only, which is why it lives under `screenshot`. A finished
    /// recording puts a file reference on the clipboard rather than a bitmap,
    /// and that costs nothing to leave there.
    ///
    /// Added after schema version 1 shipped, so it tolerates its own absence
    /// the same way `audio.enabled` does: back then every screenshot was
    /// copied, and the default reproduces that rather than quietly turning it
    /// off for everyone who already had the app.
    #[serde(default = "copy_to_clipboard_default")]
    pub copy_to_clipboard: bool,
    /// What happens once a screenshot is saved. Absent in files written before
    /// the editor existed, which only ever copied.
    #[serde(default)]
    pub after: ScreenshotAfter,
    /// Whether Esc in the preview copies the capture before closing it.
    /// Absent reads as on.
    #[serde(default = "copy_to_clipboard_default")]
    pub copy_on_esc: bool,
    /// Seconds between the pick and the grab: 0 (instant), 3, 5 or 10. Separate
    /// from the recording countdown so the screenshot default stays instant.
    #[serde(default)]
    pub countdown_seconds: u8,
}

impl ScreenshotSettings {
    /// Whether the finished screenshot goes on the clipboard. "Open editor"
    /// alone leaves it off: the edited export is what gets copied.
    pub fn copies(&self) -> bool {
        self.copy_to_clipboard && self.after != ScreenshotAfter::OpenEditor
    }

    /// Whether the finished screenshot opens in the editor.
    pub fn opens_editor(&self) -> bool {
        self.after != ScreenshotAfter::Copy
    }
}

/// The post-screenshot action. The file is saved in every case.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenshotAfter {
    #[default]
    Copy,
    OpenEditor,
    CopyAndEdit,
}

fn copy_to_clipboard_default() -> bool {
    true
}

fn hide_panel_default() -> bool {
    true
}

fn show_toast_default() -> bool {
    true
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoSettings {
    pub fps: u32,
    pub bitrate: u32,
    pub preset: String,
    pub tune: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioSettings {
    /// Whether a video recording carries a soundtrack.
    ///
    /// Added after schema version 1 shipped, so it has to tolerate its own
    /// absence: a settings file written before this field existed is still a
    /// valid file, and back then the recorder always captured audio. The
    /// default therefore reproduces the old behaviour rather than inventing a
    /// new one.
    #[serde(default = "audio_enabled_default")]
    pub enabled: bool,
    /// The microphone to mix in, by the name DirectShow opens it under.
    ///
    /// `None` is no microphone at all, which is the default and what every
    /// settings file written before this field existed means. Stored by name
    /// rather than by index because indices are assigned in enumeration order
    /// and a headset unplugged between two runs renumbers everything behind it.
    ///
    /// A name that no longer resolves is not corrected here: the recorder is
    /// the only thing that can tell, and it says so rather than silently
    /// recording from whatever took the slot.
    #[serde(default)]
    pub microphone: Option<String>,
    pub bitrate: u32,
    pub channels: u16,
}

fn audio_enabled_default() -> bool {
    true
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GifSettings {
    pub fps: u32,
    pub palette_stats_mode: String,
    pub dither: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppPaths {
    pub capture_root: PathBuf,
    pub settings_file: PathBuf,
    pub log_dir: PathBuf,
    pub temp_dir: PathBuf,
    /// Where the gallery keeps its scaled-down copies of the captures.
    ///
    /// Beside the temp directory rather than inside it: [`Self::temp_dir`] is
    /// swept of in-flight recording segments, and a cache that is deleted on
    /// every launch is a cache that has to be rebuilt on every launch.
    pub thumb_dir: PathBuf,
}

impl AppPaths {
    #[cfg(windows)]
    pub fn discover() -> Result<Self, PathDiscoveryError> {
        Ok(Self::from_roots(
            known_folder(&FOLDERID_Documents)?,
            known_folder(&FOLDERID_RoamingAppData)?,
            known_folder(&FOLDERID_LocalAppData)?,
        ))
    }

    /// macOS has no registry of relocatable known folders - all three of these
    /// are fixed by the filesystem layout - so `$HOME` and three literals cover
    /// what `SHGetKnownFolderPath` is needed for on Windows.
    ///
    /// `Caches` stands in for LocalAppData, which puts the logs under
    /// `~/Library/Caches/RapidCap/Logs` rather than the `~/Library/Logs` a mac
    /// user would look in first. Worth revisiting once `from_roots` stops
    /// naming its arguments after Windows folders.
    #[cfg(target_os = "macos")]
    pub fn discover() -> Result<Self, PathDiscoveryError> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| PathDiscoveryError("HOME is not set".into()))?;
        Ok(Self::from_roots(
            home.join("Documents"),
            home.join("Library/Application Support"),
            home.join("Library/Caches"),
        ))
    }

    pub fn from_roots(
        documents: impl AsRef<Path>,
        roaming_app_data: impl AsRef<Path>,
        local_app_data: impl AsRef<Path>,
    ) -> Self {
        Self {
            capture_root: documents.as_ref().join("RapidCap").join("Screenshots"),
            settings_file: roaming_app_data
                .as_ref()
                .join("RapidCap")
                .join("settings.json"),
            log_dir: local_app_data.as_ref().join("RapidCap").join("Logs"),
            temp_dir: local_app_data.as_ref().join("RapidCap").join("Temp"),
            thumb_dir: local_app_data.as_ref().join("RapidCap").join("Thumbnails"),
        }
    }
}

pub(crate) fn write_atomic(temp: &Path, final_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_replace(temp, final_path, bytes, true)
}

/// [`write_atomic`] without the flush to disk: still never a half-written
/// file under `final_path`, but a power cut right after can lose it. For
/// screenshots, whose pixels are already on the clipboard - the flush cost
/// 2-4 ms each and stalled for up to a second under disk load.
pub(crate) fn write_quick(temp: &Path, final_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_replace(temp, final_path, bytes, false)
}

fn write_replace(
    temp: &Path,
    final_path: &Path,
    bytes: &[u8],
    durable: bool,
) -> std::io::Result<()> {
    let parent = final_path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "output path has no parent",
        )
    })?;
    fs::create_dir_all(parent)?;
    let result = (|| {
        let started = std::time::Instant::now();
        let mut file = File::create(temp)?;
        file.write_all(bytes)?;
        if durable {
            file.sync_all()?;
        }
        drop(file);
        let written = started.elapsed();
        move_replace(temp, final_path, durable)?;
        tracing::info!(
            bytes = bytes.len(),
            durable,
            write_ms = written.as_secs_f64() * 1000.0,
            rename_ms = (started.elapsed() - written).as_secs_f64() * 1000.0,
            "file write timings"
        );
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(windows)]
fn move_replace(source: &Path, destination: &Path, durable: bool) -> std::io::Result<()> {
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: both vectors are live NUL-terminated UTF-16 paths for the call duration.
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(destination.as_ptr()),
            if durable {
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
            } else {
                MOVEFILE_REPLACE_EXISTING
            },
        )
        .map_err(|error| std::io::Error::other(error.to_string()))
    }
}

#[cfg(target_os = "macos")]
fn move_replace(source: &Path, destination: &Path, durable: bool) -> std::io::Result<()> {
    // `rename` is atomic and replaces on APFS, but on its own it only orders the
    // metadata write - the new directory entry can still be lost to a power cut.
    // Syncing the parent afterwards is what buys back the durability that
    // MOVEFILE_WRITE_THROUGH gives the Windows path.
    fs::rename(source, destination)?;
    match destination.parent().filter(|_| durable) {
        Some(parent) => File::open(parent)?.sync_all(),
        None => Ok(()),
    }
}

#[cfg(windows)]
fn known_folder(id: &GUID) -> Result<PathBuf, PathDiscoveryError> {
    // SAFETY: SHGetKnownFolderPath owns returned NUL-terminated allocation. We copy it,
    // then release exactly once with CoTaskMemFree on every decode path.
    unsafe {
        let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)
            .map_err(|error| PathDiscoveryError(error.to_string()))?;
        let decoded = raw
            .to_string()
            .map(PathBuf::from)
            .map_err(|error| PathDiscoveryError(error.to_string()));
        CoTaskMemFree(Some(raw.as_ptr().cast()));
        decoded
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PathDiscoveryError(String);

impl fmt::Display for PathDiscoveryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "failed to resolve a platform folder: {}", self.0)
    }
}

impl std::error::Error for PathDiscoveryError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// The settings file already on every machine that ran an earlier build
    /// still opens the app.
    ///
    /// `deny_unknown_fields` turns a dropped key into a hard load failure, and
    /// `load` has no fallback - a rejected file stops startup. This is the
    /// exact JSON such a machine has on disk, hotkeys and all.
    #[test]
    fn a_file_holding_the_retired_hotkeys_still_loads() {
        let stored = r#"{
            "schema_version": 1,
            "screenshot": { "png_to_jpeg_threshold_bytes": 2097152, "jpeg_quality": 90 },
            "video": { "fps": 30, "bitrate": 3000000, "preset": "p7", "tune": "hq" },
            "audio": { "enabled": true, "bitrate": 128000, "channels": 2 },
            "gif": { "fps": 15, "palette_stats_mode": "full", "dither": "sierra2_4a" },
            "countdown_seconds": 5,
            "hotkeys": {
                "region": "Alt+Q",
                "window": "Alt+Print Screen",
                "video": ["Alt+E", "Shift+Print Screen"],
                "gif": "Ctrl+Shift+Print Screen"
            }
        }"#;

        let mut settings: Settings =
            serde_json::from_str(stored).expect("a settings file from an earlier build");
        settings.migrate();
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn last_region_round_trips_and_is_left_out_when_unset() {
        let written = serde_json::to_string(&Settings::default()).unwrap();
        assert!(!written.contains("last_region"), "{written}");
        let settings = Settings {
            last_region: Some(LastRegion {
                display: r"\\.\DISPLAY2".into(),
                x: -4,
                y: 12,
                width: 640,
                height: 480,
            }),
            ..Default::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        assert_eq!(serde_json::from_str::<Settings>(&json).unwrap(), settings);
    }

    /// And the next save leaves the key behind rather than rewriting it.
    #[test]
    fn saved_settings_no_longer_carry_hotkeys() {
        let written = serde_json::to_string(&Settings::default()).unwrap();
        assert!(
            !written.contains("hotkeys"),
            "hotkeys were written back: {written}"
        );
    }

    #[test]
    fn screenshot_after_round_trips_and_drives_copy_and_editor() {
        let mut shot = Settings::default().screenshot;
        assert!(shot.copies() && !shot.opens_editor());
        shot.after = ScreenshotAfter::OpenEditor;
        assert!(!shot.copies() && shot.opens_editor());
        shot.after = ScreenshotAfter::CopyAndEdit;
        assert!(shot.copies() && shot.opens_editor());
        let json = serde_json::to_string(&shot).unwrap();
        assert!(json.contains(r#""after":"copy_and_edit""#), "{json}");
        assert_eq!(
            serde_json::from_str::<ScreenshotSettings>(&json).unwrap(),
            shot
        );
    }

    /// A file written before shortcuts and the toast existed loads with both
    /// at their defaults, and a default save writes no `shortcuts` key.
    #[test]
    fn a_file_without_shortcuts_or_toast_keys_loads_as_defaults() {
        let mut value = serde_json::to_value(Settings::default()).unwrap();
        let object = value.as_object_mut().unwrap();
        assert!(!object.contains_key("shortcuts"));
        object.remove("show_capture_toast");
        let settings: Settings = serde_json::from_value(value).unwrap();
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn rebound_shortcuts_round_trip() {
        let settings = Settings {
            show_capture_toast: false,
            shortcuts: BTreeMap::from([("capture-region".into(), "control+shift+KeyR".into())]),
            ..Settings::default()
        };
        let written = serde_json::to_string(&settings).unwrap();
        let read: Settings = serde_json::from_str(&written).unwrap();
        assert_eq!(read, settings);
    }

    #[test]
    fn the_shipped_defaults_are_names_ffmpeg_knows() {
        Settings::default()
            .validate()
            .expect("the defaults must pass their own validation");
    }

    #[test]
    fn a_dither_ffmpeg_does_not_know_is_refused_at_load() {
        let mut settings = Settings::default();
        settings.gif.dither = "sierra2_4b".into();
        let error = settings
            .validate()
            .expect_err("an unknown dither has to fail before a take depends on it");
        assert!(
            error.to_string().contains("gif.dither"),
            "the message has to name the key: {error}"
        );
    }

    #[test]
    fn an_unknown_palette_stats_mode_is_refused_at_load() {
        let mut settings = Settings::default();
        settings.gif.palette_stats_mode = "average".into();
        let error = settings
            .validate()
            .expect_err("an unknown stats mode has to fail before a take depends on it");
        assert!(
            error.to_string().contains("gif.palette_stats_mode"),
            "the message has to name the key: {error}"
        );
    }
}
