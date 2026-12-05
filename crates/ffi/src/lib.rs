//! C surface over `rapidcap-capture`, for the native macOS app.
//!
//! Every call that can fail answers with JSON on the heap: `{"error": "..."}`
//! on failure, a call-specific object on success. Strings returned from here
//! belong to Rust and go back through [`rc_free`]. JSON rather than a C struct
//! per call keeps the header a page long and lets the Swift side decode with
//! `Codable`, which it already does for the settings file itself.
//!
//! Stateless apart from a recording handle: settings are read from disk on
//! every capture, so whatever the Swift side last saved is what the capture
//! uses, with no second copy in here to drift.

use std::{
    ffi::{CStr, CString, OsString, c_char},
    fs,
    path::{Path, PathBuf},
    process::Command,
    ptr,
    sync::Arc,
    time::Duration,
};

use rapidcap_capture::{
    AnnotateError, Annotation, AppPaths, Beautify, CaptureKind, CaptureTarget, DEFAULT_THRESHOLD,
    FrozenScreen, LastRegion, PhysicalRegion, PixelGrid, RawFrame, RecordingSession, Settings,
    SettingsStore, capture_and_save, edited_path, encode_gif, ffmpeg_path, hold_frozen,
    measure_edges, media_duration, microphones, recording_paths, release_frozen, render,
    save_rendered, save_trimmed, write_clipboard, write_clipboard_file,
};
use serde_json::{Value, json};

fn into_c(value: Value) -> *mut c_char {
    // JSON never contains an interior NUL - serde escapes it as \u0000.
    CString::new(value.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

fn error(message: impl ToString) -> *mut c_char {
    into_c(json!({ "error": message.to_string() }))
}

/// # Safety
/// `text` is null or a NUL-terminated string valid for the call.
unsafe fn read(text: *const c_char) -> Option<String> {
    (!text.is_null()).then(|| {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    })
}

fn context() -> Result<(AppPaths, Settings), String> {
    let paths = AppPaths::discover().map_err(|error| error.to_string())?;
    let settings = SettingsStore::new(paths.settings_file.clone())
        .load()
        .map_err(|error| error.to_string())?;
    Ok((paths, settings))
}

fn region(x: i32, y: i32, width: u32, height: u32) -> PhysicalRegion {
    PhysicalRegion {
        x,
        y,
        width,
        height,
    }
}

/// Free a string this library returned. Null is accepted and ignored.
///
/// # Safety
/// `text` came from this library and has not been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_free(text: *mut c_char) {
    if !text.is_null() {
        drop(unsafe { CString::from_raw(text) });
    }
}

/// `{"settings": {...}, "paths": {...}, "version": "..."}`.
///
/// Creates the settings file with defaults when there is none, which is what
/// the Windows app does on first launch too.
#[unsafe(no_mangle)]
pub extern "C" fn rc_load() -> *mut c_char {
    match context() {
        Ok((paths, settings)) => into_c(json!({
            "settings": settings,
            "paths": {
                "capture_root": paths.capture_root,
                "settings_file": paths.settings_file,
                "temp_dir": paths.temp_dir,
                "thumb_dir": paths.thumb_dir,
            },
            "version": env!("CARGO_PKG_VERSION"),
        })),
        Err(message) => error(message),
    }
}

/// Validate and write the settings file. `{}` on success.
///
/// # Safety
/// `json` is a NUL-terminated string valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_save_settings(json: *const c_char) -> *mut c_char {
    let Some(text) = (unsafe { read(json) }) else {
        return error("no settings given");
    };
    // Whole settings or nothing: a partial object is a caller bug, not a patch.
    let incoming: Value =
        match serde_json::from_str::<Settings>(&text).and_then(|_| serde_json::from_str(&text)) {
            Ok(value) => value,
            Err(problem) => return error(problem),
        };
    let paths = match AppPaths::discover() {
        Ok(paths) => paths,
        Err(problem) => return error(problem),
    };
    let store = SettingsStore::new(paths.settings_file);
    // Laid over what is on disk, so keys the Swift structs do not mirror -
    // shortcuts, the toast, `screenshot.after` - survive a save from the Mac.
    // A file that does not load is never overwritten: it may be one a newer
    // version wrote, and the user's settings are in it.
    let mut merged = match store.load() {
        Ok(stored) => match serde_json::to_value(&stored) {
            Ok(value) => value,
            Err(problem) => return error(problem),
        },
        Err(problem) => return error(format!("settings were not saved: {problem}")),
    };
    overlay(&mut merged, incoming);
    let mut settings: Settings = match serde_json::from_value(merged) {
        Ok(settings) => settings,
        Err(problem) => return error(problem),
    };
    // A v1 file read before the update comes back as v1; it saves as v2.
    settings.migrate();
    match store.save(&settings) {
        Ok(()) => into_c(json!({})),
        Err(problem) => error(problem),
    }
}

/// `patch`'s keys written into `base`, objects merged key by key.
fn overlay(base: &mut Value, patch: Value) {
    match (base, patch) {
        (Value::Object(base), Value::Object(patch)) => {
            for (key, value) in patch {
                match base.get_mut(&key) {
                    Some(slot) if slot.is_object() && value.is_object() => overlay(slot, value),
                    _ => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, patch) => *base = patch,
    }
}

/// Store the last region shot and nothing else: every other setting on disk
/// stays as it is. Nothing is written when the settings file does not load.
/// `display` is the platform's display id; the rest are that display's own
/// pixels.
///
/// # Safety
/// `display` is a NUL-terminated string valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_set_last_region(
    display: *const c_char,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> *mut c_char {
    let Some(display) = (unsafe { read(display) }) else {
        return error("no display given");
    };
    let paths = match AppPaths::discover() {
        Ok(paths) => paths,
        Err(problem) => return error(problem),
    };
    let store = SettingsStore::new(paths.settings_file);
    let mut settings = match store.load() {
        Ok(settings) => settings,
        Err(problem) => return error(format!("last region not saved: {problem}")),
    };
    settings.last_region = Some(LastRegion {
        display,
        x,
        y,
        width,
        height,
    });
    match store.save(&settings) {
        Ok(()) => into_c(json!({})),
        Err(problem) => error(problem),
    }
}

/// Capture a region of the desktop, save it, and copy it when the settings
/// say so. The region is in global Core Graphics device pixels: points from
/// the top-left of the main display, times the backing scale.
///
/// `process_name` names the file (`Safari_...png`); null means a region.
/// `{"path": "...", "width": n, "height": n}`.
///
/// # Safety
/// `process_name` is null or a NUL-terminated string valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_screenshot(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    process_name: *const c_char,
) -> *mut c_char {
    let (paths, settings) = match context() {
        Ok(context) => context,
        Err(message) => return error(message),
    };
    let region = region(x, y, width, height);
    let target = match unsafe { read(process_name) } {
        Some(process_name) => CaptureTarget::Window {
            hwnd: 0,
            region,
            process_name,
        },
        None => CaptureTarget::Region(region),
    };
    let saved = match capture_and_save(&target, &settings, &paths) {
        Ok(saved) => saved,
        Err(problem) => return error(problem),
    };
    // A failed copy does not undo a saved file: the capture is on disk, which
    // is the half that matters, and the Swift side says so.
    let clipboard = if settings.screenshot.copy_to_clipboard {
        write_clipboard(&saved)
            .err()
            .map(|problem| problem.to_string())
    } else {
        None
    };
    into_c(json!({
        "path": saved.path,
        "width": saved.width,
        "height": saved.height,
        "clipboard_error": clipboard,
    }))
}

/// Make a still of one display the source of the next screenshot, so the
/// file holds exactly the pixels the overlay showed. `bgra` is top-down BGRA
/// rows of `stride` bytes; the bounds are global Core Graphics device pixels,
/// the same space as `rc_screenshot`. A later `rc_screenshot` whose region
/// lies outside it captures live.
///
/// # Safety
/// `bgra` points at `stride * height` readable bytes for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_hold_frozen(
    bgra: *const u8,
    stride: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> *mut c_char {
    if bgra.is_null() || width == 0 || height == 0 || u64::from(stride) < u64::from(width) * 4 {
        return error("the frozen frame is empty or malformed");
    }
    let length = stride as usize * height as usize;
    let bytes = unsafe { std::slice::from_raw_parts(bgra, length) }.to_vec();
    hold_frozen(Arc::new(FrozenScreen {
        bounds: region(x, y, width, height),
        frame: RawFrame {
            bytes,
            width,
            height,
            stride,
        },
    }));
    into_c(json!({}))
}

/// Forget the held still: the selection was cancelled.
#[unsafe(no_mangle)]
pub extern "C" fn rc_release_frozen() {
    release_frozen();
}

/// An FFmpeg recording in progress. Opaque to C.
pub struct Recording(RecordingSession);

/// Start recording a region. `kind` 0 is MP4 video, 1 is GIF.
///
/// Returns the handle, or null with `*error_out` set to a JSON error the
/// caller frees.
///
/// # Safety
/// `error_out` is null or points at writable storage for one pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_record_start(
    kind: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    error_out: *mut *mut c_char,
) -> *mut Recording {
    let fail = |message: String| {
        if !error_out.is_null() {
            unsafe { *error_out = error(message) };
        }
        ptr::null_mut()
    };
    let (paths, settings) = match context() {
        Ok(context) => context,
        Err(message) => return fail(message),
    };
    let kind = if kind == 1 {
        CaptureKind::Gif
    } else {
        CaptureKind::Video
    };
    let target = CaptureTarget::Region(region(x, y, width, height));
    match RecordingSession::start(kind, &target, &settings, &paths) {
        Ok(session) => Box::into_raw(Box::new(Recording(session))),
        Err(problem) => fail(problem.to_string()),
    }
}

/// `{}` or an error.
///
/// # Safety
/// `recording` came from [`rc_record_start`] and has not been stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_record_pause(recording: *mut Recording) -> *mut c_char {
    match unsafe { recording.as_mut() } {
        Some(Recording(session)) => match session.pause() {
            Ok(()) => into_c(json!({})),
            Err(problem) => error(problem),
        },
        None => error("no recording"),
    }
}

/// `{}` or an error.
///
/// # Safety
/// `recording` came from [`rc_record_start`] and has not been stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_record_resume(recording: *mut Recording) -> *mut c_char {
    match unsafe { recording.as_mut() } {
        Some(Recording(session)) => match session.resume() {
            Ok(()) => into_c(json!({})),
            Err(problem) => error(problem),
        },
        None => error("no recording"),
    }
}

/// Finish the file and put a reference to it on the clipboard.
/// `{"path": "..."}`. Consumes the handle either way.
///
/// # Safety
/// `recording` came from [`rc_record_start`] and has not been stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_record_stop(recording: *mut Recording) -> *mut c_char {
    if recording.is_null() {
        return error("no recording");
    }
    let Recording(session) = *unsafe { Box::from_raw(recording) };
    match session.stop() {
        Ok(path) => {
            let clipboard = write_clipboard_file(&path)
                .err()
                .map(|problem| problem.to_string());
            into_c(json!({ "path": path, "clipboard_error": clipboard }))
        }
        Err(problem) => error(problem),
    }
}

/// Throw the recording away. Consumes the handle.
///
/// # Safety
/// `recording` came from [`rc_record_start`] and has not been stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_record_cancel(recording: *mut Recording) {
    if !recording.is_null() {
        let Recording(session) = *unsafe { Box::from_raw(recording) };
        let _ = session.cancel();
    }
}

/// Where a recording made outside FFmpeg goes: the macOS app records through
/// ScreenCaptureKit and files it exactly as [`rc_record_start`] would.
/// Creates both directories. A video is written straight to its MP4; a GIF's
/// frames go to a ProRes `.mov` that [`rc_encode_gif`] turns into the GIF.
/// `{"temp": "<temp>/<stem>.part.mp4|mov", "final": "<root>/<yyyy-mm>/<stem>.mp4|gif"}`.
#[unsafe(no_mangle)]
pub extern "C" fn rc_recording_paths(gif: bool) -> *mut c_char {
    let (paths, _) = match context() {
        Ok(context) => context,
        Err(message) => return error(message),
    };
    let (kind, temp) = if gif {
        (CaptureKind::Gif, "part.mov")
    } else {
        (CaptureKind::Video, "part.mp4")
    };
    match recording_paths(kind, &paths) {
        Ok((temp_stem, final_path)) => into_c(json!({
            "temp": temp_stem.with_extension(temp),
            "final": final_path,
        })),
        Err(problem) => error(problem),
    }
}

/// Make `gif` from a finished capture file, with the palette the saved
/// settings name. `{}` on success; on failure the capture file is kept.
///
/// # Safety
/// `source` and `gif` are NUL-terminated strings valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_encode_gif(source: *const c_char, gif: *const c_char) -> *mut c_char {
    let (Some(source), Some(gif)) = (unsafe { read(source) }, unsafe { read(gif) }) else {
        return error("no file given");
    };
    let (_, settings) = match context() {
        Ok(context) => context,
        Err(message) => return error(message),
    };
    let made = ffmpeg_path()
        .and_then(|ffmpeg| encode_gif(&ffmpeg, &settings, Path::new(&source), Path::new(&gif)));
    match made {
        Ok(_) => into_c(json!({})),
        Err(problem) => error(problem),
    }
}

/// `{"microphones": ["..."]}` or an error.
#[unsafe(no_mangle)]
pub extern "C" fn rc_microphones() -> *mut c_char {
    match microphones() {
        Ok(names) => into_c(json!({ "microphones": names })),
        Err(problem) => error(problem),
    }
}

/// Copy a file reference to the clipboard: the gallery's Copy action.
///
/// # Safety
/// `path` is a NUL-terminated string valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_copy_file(path: *const c_char) -> *mut c_char {
    let Some(path) = (unsafe { read(path) }) else {
        return error("no path given");
    };
    match write_clipboard_file(Path::new(&path)) {
        Ok(()) => into_c(json!({})),
        Err(problem) => error(problem),
    }
}

/// Put separately recorded sound into a finished video, in place: system
/// audio, the microphone, or both mixed into one track.
///
/// The macOS recorder takes the picture apart from the sound, so they meet
/// here after all have stopped. They stop together but do not start
/// together, so each track is lined up by its end: trimmed at the front when
/// it runs longer than the video, delayed when it runs shorter. Either track
/// may be null; with both null the video is left as it is.
/// `{}` on success; on failure the video is left as it was, without sound.
///
/// # Safety
/// `video` is a NUL-terminated string valid for the call; `audio` and `mic`
/// are null or one too.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_mux_audio(
    video: *const c_char,
    audio: *const c_char,
    audio_seconds: f64,
    mic: *const c_char,
    mic_seconds: f64,
) -> *mut c_char {
    let Some(video) = (unsafe { read(video) }) else {
        return error("no file given");
    };
    let tracks: Vec<(PathBuf, f64)> = [
        (unsafe { read(audio) }, audio_seconds),
        (unsafe { read(mic) }, mic_seconds),
    ]
    .into_iter()
    .filter_map(|(path, seconds)| Some((PathBuf::from(path?), seconds)))
    .collect();
    match mux_audio(Path::new(&video), &tracks) {
        Ok(()) => into_c(json!({})),
        Err(problem) => error(problem),
    }
}

/// FFmpeg arguments that put `tracks` under `video`'s picture into `joined`.
/// Each track carries its offset: positive waits that long, negative cuts
/// that much from its front. One track is copied, its wait an `-itsoffset`.
/// Two are mixed into one AAC track; `amix` mixes samples from each input's
/// start and ignores timestamps, so there the wait is real silence
/// (`adelay`), and the default normalisation keeps the sum from clipping, as
/// on Windows.
fn mux_args(video: &Path, tracks: &[(PathBuf, f64)], joined: &Path) -> Vec<OsString> {
    let mix = tracks.len() > 1;
    let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-y", "-i"]
        .map(OsString::from)
        .into();
    args.push(video.into());
    for (track, late) in tracks {
        if *late < 0.0 {
            args.extend(["-ss".into(), format!("{:.3}", -late).into()]);
        } else if !mix {
            args.extend(["-itsoffset".into(), format!("{late:.3}").into()]);
        }
        args.extend(["-i".into(), track.into()]);
    }
    if mix {
        let mut graph = String::new();
        for (index, (_, late)) in tracks.iter().enumerate() {
            let input = index + 1;
            let delay = (late.max(0.0) * 1000.0).round() as u64;
            graph.push_str(&format!("[{input}:a]adelay={delay}:all=1[d{input}];"));
        }
        for input in 1..=tracks.len() {
            graph.push_str(&format!("[d{input}]"));
        }
        graph.push_str(&format!("amix=inputs={}:duration=longest[a]", tracks.len()));
        args.extend(["-filter_complex".into(), graph.into()]);
        args.extend(
            [
                "-map", "0:v:0", "-map", "[a]", "-c:v", "copy", "-c:a", "aac", "-b:a", "192k",
            ]
            .map(OsString::from),
        );
    } else {
        args.extend(["-map", "0:v:0", "-map", "1:a:0", "-c", "copy"].map(OsString::from));
    }
    args.extend(["-movflags".into(), "+faststart".into(), joined.into()]);
    args
}

fn mux_audio(video: &Path, tracks: &[(PathBuf, f64)]) -> Result<(), String> {
    if tracks.is_empty() {
        return Ok(());
    }
    let ffmpeg = ffmpeg_path().map_err(|problem| problem.to_string())?;
    let length = media_duration(&ffmpeg, video).map(|video| video.as_secs_f64());
    let aligned: Vec<(PathBuf, f64)> = tracks
        .iter()
        .map(|(track, seconds)| (track.clone(), length.map_or(0.0, |video| video - seconds)))
        .collect();
    let joined = video.with_extension("audio.mp4");
    let output = Command::new(&ffmpeg)
        .args(mux_args(video, &aligned, &joined))
        .output()
        .map_err(|problem| format!("ffmpeg did not start: {problem}"))?;
    if !output.status.success() {
        let _ = fs::remove_file(&joined);
        return Err(format!(
            "adding audio failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    fs::rename(&joined, video).map_err(|problem| format!("adding audio failed: {problem}"))?;
    for (track, _) in tracks {
        let _ = fs::remove_file(track);
    }
    Ok(())
}

/// The video preview's "Save trimmed": `from..to` seconds of `source` into
/// `<stem>-trimmed[-n].<ext>` beside it (a GIF stays a GIF), through the
/// same core trim the Windows player uses. `{"path": "..."}` or an error.
///
/// # Safety
/// `source` is a NUL-terminated string valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_save_trimmed(source: *const c_char, from: f64, to: f64) -> *mut c_char {
    let Some(source) = (unsafe { read(source) }) else {
        return error("no file given");
    };
    if !(from.is_finite() && to.is_finite() && from >= 0.0 && to > from) {
        return error("the trim is empty");
    }
    match save_trimmed(
        Path::new(&source),
        Duration::from_secs_f64(from),
        Duration::from_secs_f64(to),
    ) {
        Ok(path) => into_c(json!({ "path": path })),
        Err(problem) => error(problem),
    }
}

/// The pixel ruler: the same-colour run through (`x`, `y`) of a top-down
/// BGRA still of `stride`-byte rows. `outer` (Shift) also crosses the band
/// that stopped the scan. `{"left","right","top","bottom"}`: inclusive pixel
/// coordinates of the last same-colour pixel each way, or an error when the
/// point is off the image.
///
/// # Safety
/// `bgra` is null or points at `stride * height` readable bytes for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_measure(
    bgra: *const u8,
    stride: u32,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    outer: bool,
) -> *mut c_char {
    if bgra.is_null() || stride < width.saturating_mul(4) {
        return error("no image given");
    }
    let bytes = unsafe { std::slice::from_raw_parts(bgra, stride as usize * height as usize) };
    let grid = PixelGrid {
        bytes,
        width,
        height,
        stride,
    };
    match measure_edges(&grid, x, y, DEFAULT_THRESHOLD, outer) {
        Some(edges) => into_c(json!({
            "left": edges.left,
            "right": edges.right,
            "top": edges.top,
            "bottom": edges.bottom,
        })),
        None => error("the point is off the image"),
    }
}

/// The editor's text font: the same file the Windows editor renders with,
/// so a saved picture is the same on both platforms.
const FONT: &[u8] = include_bytes!("../../desktop/assets/fonts/Inter-SemiBold.ttf");

/// Draw `annotations` (JSON array of `Annotation`) over `source`, frame it per
/// `beautify` (JSON `Beautify`), and write the PNG or JPEG to `out`.
fn render_to(source: &str, annotations: &str, beautify: &str, out: &Path) -> Result<(), String> {
    let annotations: Vec<Annotation> = serde_json::from_str(annotations)
        .map_err(|problem| format!("bad annotations: {problem}"))?;
    let beautify: Beautify =
        serde_json::from_str(beautify).map_err(|problem| format!("bad beautify: {problem}"))?;
    let image = image::open(source)
        .map_err(|problem| format!("could not read {source}: {problem}"))?
        .into_rgba8();
    let (width, height) = image.dimensions();
    render(image.as_raw(), width, height, &annotations, &beautify, FONT)
        .and_then(|rendered| save_rendered(&rendered, out))
        .map_err(|problem: AnnotateError| problem.to_string())
}

/// The editor's Save. `out` null writes `<stem>-edited.png` beside `source`.
/// `{"path": "..."}` or an error.
///
/// # Safety
/// Every pointer but `out` is a NUL-terminated string valid for the call;
/// `out` is null or one too.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_render_file(
    source: *const c_char,
    annotations: *const c_char,
    beautify: *const c_char,
    out: *const c_char,
) -> *mut c_char {
    let (Some(source), Some(annotations), Some(beautify)) = (
        unsafe { read(source) },
        unsafe { read(annotations) },
        unsafe { read(beautify) },
    ) else {
        return error("no picture or annotations given");
    };
    let out = unsafe { read(out) }.map_or_else(|| edited_path(Path::new(&source)), Into::into);
    match render_to(&source, &annotations, &beautify, &out) {
        Ok(()) => into_c(json!({ "path": out })),
        Err(problem) => error(problem),
    }
}

/// `{"path": "..."}`: where the editor's Save writes for `path`.
///
/// # Safety
/// `path` is a NUL-terminated string valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_edited_path(path: *const c_char) -> *mut c_char {
    match unsafe { read(path) } {
        Some(path) => into_c(json!({ "path": edited_path(Path::new(&path)) })),
        None => error("no path given"),
    }
}

/// Copies made in this process, so two exports never share a temp file.
static PREVIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The editor's Copy: the same render into a fresh `<temp>/edit-<pid>-<n>.png`,
/// kept for the clipboard. Needs only the app paths, not a readable
/// settings file. `{"path": "..."}` or an error.
///
/// # Safety
/// Every pointer is a NUL-terminated string valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_render_preview(
    source: *const c_char,
    annotations: *const c_char,
    beautify: *const c_char,
) -> *mut c_char {
    let (Some(source), Some(annotations), Some(beautify)) = (
        unsafe { read(source) },
        unsafe { read(annotations) },
        unsafe { read(beautify) },
    ) else {
        return error("no picture or annotations given");
    };
    let paths = match AppPaths::discover() {
        Ok(paths) => paths,
        Err(problem) => return error(problem),
    };
    if let Err(problem) = fs::create_dir_all(&paths.temp_dir) {
        return error(problem);
    }
    let n = PREVIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let out = paths
        .temp_dir
        .join(format!("edit-{}-{n}.png", std::process::id()));
    match render_to(&source, &annotations, &beautify, &out) {
        Ok(()) => into_c(json!({ "path": out })),
        Err(problem) => error(problem),
    }
}

/// Characters of `text` the editor font has no glyph for: the render would
/// leave them out. Whitespace and control characters are not counted.
fn missing_glyphs(text: &str) -> String {
    let Ok(face) = ttf_parser::Face::parse(FONT, 0) else {
        return String::new();
    };
    let mut missing = String::new();
    for c in text.chars() {
        if !c.is_whitespace()
            && !c.is_control()
            && face.glyph_index(c).is_none()
            && !missing.contains(c)
        {
            missing.push(c);
        }
    }
    missing
}

/// `{"missing": "..."}`: the characters of `text` a saved picture cannot
/// show; empty when all of them can.
///
/// # Safety
/// `text` is a NUL-terminated string valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rc_missing_glyphs(text: *const c_char) -> *mut c_char {
    let text = unsafe { read(text) }.unwrap_or_default();
    into_c(json!({ "missing": missing_glyphs(&text) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take(text: *mut c_char) -> Value {
        let value = serde_json::from_str(&unsafe { CStr::from_ptr(text) }.to_string_lossy())
            .expect("valid JSON");
        unsafe { rc_free(text) };
        value
    }

    #[test]
    fn a_held_still_is_what_the_screenshot_is_cut_from() {
        // 3x2 BGRA with a padded stride. The loupe reads B,G,R at (1, 0) as
        // #RRGGBB; the saved RGBA must carry the same three bytes.
        let mut bgra = [0u8; 16 * 2];
        bgra[4..8].copy_from_slice(&[0x56, 0x34, 0x12, 255]);
        let answer = take(unsafe { rc_hold_frozen(bgra.as_ptr(), 16, 100, 50, 3, 2) });
        assert_eq!(answer, json!({}));
        let frame =
            rapidcap_capture::take_frozen_crop(&CaptureTarget::Region(region(101, 50, 2, 2)))
                .expect("the held still covers the region");
        assert_eq!(&frame.rgba[..3], &[0x12, 0x34, 0x56]);
        rc_release_frozen();
    }

    #[test]
    fn overlay_keeps_keys_the_patch_does_not_name() {
        let mut base = json!({ "a": 1, "screenshot": { "after": "copy", "copy_on_esc": true } });
        overlay(
            &mut base,
            json!({ "screenshot": { "copy_on_esc": false }, "b": 2 }),
        );
        assert_eq!(
            base,
            json!({ "a": 1, "b": 2, "screenshot": { "after": "copy", "copy_on_esc": false } })
        );
    }

    #[test]
    fn errors_are_json_objects() {
        assert_eq!(take(error("boom")), json!({ "error": "boom" }));
    }

    #[test]
    fn settings_that_fail_to_parse_are_reported_not_saved() {
        let input = CString::new("{\"schema_version\": 1}").unwrap();
        let answer = take(unsafe { rc_save_settings(input.as_ptr()) });
        assert!(answer["error"].is_string(), "{answer}");
    }

    #[test]
    fn a_null_recording_is_an_error_not_a_crash() {
        assert!(take(unsafe { rc_record_stop(ptr::null_mut()) })["error"].is_string());
        assert!(take(unsafe { rc_record_pause(ptr::null_mut()) })["error"].is_string());
        unsafe { rc_record_cancel(ptr::null_mut()) };
    }

    fn text(value: &str) -> CString {
        CString::new(value).unwrap()
    }

    #[test]
    fn render_file_draws_the_shared_json_and_crops() {
        let dir = std::env::temp_dir().join(format!("rc-ffi-render-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("shot.png");
        image::RgbaImage::from_pixel(40, 30, image::Rgba([255, 255, 255, 255]))
            .save(&source)
            .unwrap();
        let marks = text(
            r#"[{"kind":"rect","a":{"x":2,"y":2},"b":{"x":20,"y":20},"color":[255,0,0],"width":4},
                {"kind":"step","at":{"x":10,"y":10},"n":1,"color":[0,0,255],"size":12}]"#,
        );
        let beautify = text(r#"{"crop":[{"x":0,"y":0},{"x":30,"y":25}]}"#);
        let src = text(source.to_str().unwrap());
        let answer = take(unsafe {
            rc_render_file(src.as_ptr(), marks.as_ptr(), beautify.as_ptr(), ptr::null())
        });
        let written = dir.join("shot-edited.png");
        assert_eq!(answer, json!({ "path": written }));
        let back = image::open(&written).unwrap().into_rgba8();
        assert_eq!(back.dimensions(), (30, 25));
        assert_eq!(back.get_pixel(2, 10).0[..3], [255, 0, 0]);
        assert_eq!(back.get_pixel(5, 10).0[2], 255, "step disc is blue");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_file_reports_bad_json() {
        let src = text("/nonexistent.png");
        let bad = text("[{\"kind\":\"nope\"}]");
        let empty = text("{}");
        let answer = take(unsafe {
            rc_render_file(src.as_ptr(), bad.as_ptr(), empty.as_ptr(), ptr::null())
        });
        assert!(
            answer["error"]
                .as_str()
                .unwrap()
                .starts_with("bad annotations"),
            "{answer}"
        );
    }

    #[test]
    fn missing_glyphs_names_what_inter_cannot_draw() {
        assert_eq!(missing_glyphs("Hi, Toshkent! 12"), "");
        assert_eq!(missing_glyphs("a 漢字漢"), "漢字");
    }

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn one_track_is_copied_with_its_offset() {
        let args = strings(mux_args(
            Path::new("v.mp4"),
            &[(PathBuf::from("a.m4a"), 0.25)],
            Path::new("v.audio.mp4"),
        ));
        let joined = args.join(" ");
        assert!(
            joined.contains("-i v.mp4 -itsoffset 0.250 -i a.m4a"),
            "{joined}"
        );
        assert!(joined.contains("-map 0:v:0 -map 1:a:0 -c copy"), "{joined}");
        assert!(!joined.contains("amix"), "{joined}");
        assert_eq!(args.last().map(String::as_str), Some("v.audio.mp4"));
    }

    #[test]
    fn system_audio_and_microphone_mix_into_one_track() {
        let joined = strings(mux_args(
            Path::new("v.mp4"),
            &[
                (PathBuf::from("a.m4a"), -0.5),
                (PathBuf::from("m.m4a"), 0.25),
            ],
            Path::new("o.mp4"),
        ))
        .join(" ");
        // A late track waits as silence, not as a timestamp amix ignores.
        assert!(joined.contains("-ss 0.500 -i a.m4a -i m.m4a"), "{joined}");
        assert!(!joined.contains("-itsoffset"), "{joined}");
        assert!(
            joined.contains(
                "[1:a]adelay=0:all=1[d1];[2:a]adelay=250:all=1[d2];\
                 [d1][d2]amix=inputs=2:duration=longest[a]"
            ),
            "{joined}"
        );
        assert!(!joined.contains("normalize=0"), "{joined}");
        assert!(joined.contains("-map [a] -c:v copy -c:a aac"), "{joined}");
    }

    #[test]
    fn measure_finds_the_run_under_the_point() {
        // 6x3 BGRA, stride padded to 28: white with a black column at x = 4.
        let mut bgra = [255u8; 28 * 3];
        for row in 0..3 {
            bgra[row * 28 + 16..row * 28 + 20].copy_from_slice(&[0, 0, 0, 255]);
        }
        let answer = take(unsafe { rc_measure(bgra.as_ptr(), 28, 6, 3, 1, 1, false) });
        assert_eq!(
            answer,
            json!({ "left": 0, "right": 3, "top": 0, "bottom": 2 })
        );
        let off = take(unsafe { rc_measure(bgra.as_ptr(), 28, 6, 3, 9, 1, false) });
        assert!(off["error"].is_string(), "{off}");
    }

    #[test]
    fn an_empty_trim_is_refused_before_ffmpeg() {
        let source = CString::new("clip.mp4").unwrap();
        let answer = take(unsafe { rc_save_trimmed(source.as_ptr(), 2.0, 1.0) });
        assert_eq!(answer, json!({ "error": "the trim is empty" }));
    }
}
