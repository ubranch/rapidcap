//! Video playback for the preview window.
//!
//! GPUI draws images, not video, so the player is two FFmpeg processes and a
//! clock. One decodes the picture to raw BGRA at the size the window shows it
//! (never the full 4K frame: a recording of a big screen would otherwise be
//! 33 MB per frame) and the other decodes the sound to 48 kHz stereo floats.
//! A thread reads each pipe; the UI thread only picks the frame that is due.
//!
//! The sound goes to the default output through WASAPI, from the `windows`
//! crate the app already links, with Windows doing the resampling to the
//! device's mix format. Its device clock is the master: the picture follows
//! how much sound the speaker has actually played, so the two cannot drift.
//! A clip without sound, or a machine without an output device, falls back to
//! the wall clock from the first frame shown.
//!
//! There is no pause inside a pipeline. Pause drops it and play starts a new
//! one at the paused position, the same as a seek, which keeps every state of
//! the player down to "running" or "gone".

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gpui::RenderImage;
use image::{Frame, RgbaImage};

/// What one `ffmpeg -i` says about a video, enough to set up both pipes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Probe {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: Duration,
    pub audio: bool,
}

/// Run FFmpeg on `source` with no output and read its description of the input.
pub fn probe(source: &Path) -> Option<Probe> {
    let mut command = ffmpeg().ok()?;
    let output = command
        .args(["-hide_banner", "-nostdin", "-i"])
        .arg(source)
        .stdout(Stdio::null())
        .output()
        .ok()?;
    parse_probe(&String::from_utf8_lossy(&output.stderr))
}

/// The `Video:` stream line's `1920x1080` and `30 fps`, plus whether there is
/// an `Audio:` stream at all. An unreadable frame rate becomes 30, capped at
/// 60, because the frame rate only sets how often the picture changes.
pub fn parse_probe(stderr: &str) -> Option<Probe> {
    let video = stderr.lines().find(|line| line.contains("Video:"))?;
    let (width, height) = video.split([' ', ',']).find_map(|token| {
        let (w, h) = token.split_once('x')?;
        let w: u32 = w.parse().ok()?;
        let h: u32 = h.parse().ok()?;
        (w > 0 && h > 0).then_some((w, h))
    })?;
    let fps = video
        .split(',')
        .find_map(|part| part.trim().strip_suffix(" fps")?.parse::<f64>().ok())
        .filter(|fps| fps.is_finite() && *fps > 0.0)
        .unwrap_or(30.0)
        .min(60.0);
    Some(Probe {
        width,
        height,
        fps,
        duration: rapidcap_capture::parse_duration(stderr).unwrap_or_default(),
        audio: stderr.lines().any(|line| line.contains("Audio:")),
    })
}

/// The decode size: `source` fitted inside `view` (device pixels), never
/// larger than the source, with even sides because the scaler wants them.
pub fn fit(source: (u32, u32), view: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (source.0.max(1) as f64, source.1.max(1) as f64);
    let scale = (view.0 as f64 / sw).min(view.1 as f64 / sh).min(1.0);
    let even = |side: f64| ((side * scale) as u32 / 2 * 2).max(2);
    (even(sw), even(sh))
}

/// Where a click at `x` on a bar from `left`, `width` wide, seeks to.
pub fn seek_target(x: f32, left: f32, width: f32, duration: Duration) -> Duration {
    if width <= 0.0 {
        return Duration::ZERO;
    }
    duration.mul_f32(((x - left) / width).clamp(0.0, 1.0))
}

/// `00:07 / 01:23`. Elapsed rounds down like every player; the total and a
/// finished clip use the gallery badge, which rounds up.
pub fn time_label(position: Duration, duration: Duration) -> String {
    let total = crate::thumbs::duration_label(duration);
    if position >= duration {
        return format!("{total} / {total}");
    }
    let seconds = position.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
    let elapsed = if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    };
    format!("{elapsed} / {total}")
}

/// `00:02.1`: a trim point to the tenth, rounded down so it never claims a
/// frame past the one under the handle.
pub fn trim_clock(at: Duration) -> String {
    let tenths = at.as_millis() / 100;
    let (seconds, tenth) = (tenths / 10, tenths % 10);
    let (hours, minutes, seconds) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}.{tenth}")
    } else {
        format!("{minutes:02}:{seconds:02}.{tenth}")
    }
}

/// `clip-trimmed.mp4` beside `source`, or `clip-trimmed-2.mp4` and up when
/// an earlier trim is already there: a second trim never overwrites the first.
pub fn trimmed_path(source: &Path) -> PathBuf {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let ext = source.extension().unwrap_or_default().to_string_lossy();
    let dir = source.parent().unwrap_or(Path::new(""));
    (1..)
        .map(|n| {
            let suffix = if n == 1 {
                String::new()
            } else {
                format!("-{n}")
            };
            dir.join(format!("{stem}-trimmed{suffix}.{ext}"))
        })
        .find(|path| !path.exists())
        .expect("an unused name")
}

/// FFmpeg arguments that cut `from..to` out of `source` into `output`.
///
/// An MP4 cut from its very start is a stream copy: the file starts on a
/// keyframe and the end cut needs none, so nothing is decoded. Any other start
/// would snap back to the keyframe before it under `-c copy`, so it is encoded
/// again with the recorder's encoder. A GIF is always encoded again, with one
/// palette for the cut, the way the recorder makes it.
pub fn trim_args(source: &Path, output: &Path, from: Duration, to: Duration) -> Vec<OsString> {
    let gif = is_gif(source);
    let mut args: Vec<OsString> = ["-hide_banner", "-nostdin", "-loglevel", "error"]
        .map(OsString::from)
        .into();
    if !from.is_zero() {
        args.extend(["-ss".into(), format!("{:.3}", from.as_secs_f64()).into()]);
    }
    args.extend(["-to".into(), format!("{:.3}", to.as_secs_f64()).into()]);
    args.extend(["-i".into(), source.as_os_str().to_owned()]);
    let tail: &[&str] = if gif {
        &[
            "-filter_complex",
            "[0:v]split[pg][pu];[pg]palettegen=stats_mode=full:reserve_transparent=0[pal];\
             [pu][pal]paletteuse=dither=sierra2_4a[v]",
            "-map",
            "[v]",
            "-f",
            "gif",
        ]
    } else if from.is_zero() {
        &["-c", "copy", "-movflags", "+faststart", "-f", "mp4"]
    } else {
        &[
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p7",
            "-cq",
            "19",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ]
    };
    args.extend(tail.iter().map(OsString::from));
    args.extend(["-y".into(), output.as_os_str().to_owned()]);
    args
}

fn is_gif(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"))
}

/// Write `from..to` of `source` to a new file beside it and return its path.
/// FFmpeg writes a `.part` file that is renamed only once it is whole, so the
/// gallery never lists a half-written trim.
pub fn save_trimmed(source: &Path, from: Duration, to: Duration) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(to > from, "the trim is empty");
    let output = trimmed_path(source);
    let part = output.with_extension("part");
    let result = ffmpeg()?
        .args(trim_args(source, &part, from, to))
        .stdout(Stdio::null())
        .output()?;
    if !result.status.success() {
        let _ = std::fs::remove_file(&part);
        anyhow::bail!(
            "FFmpeg exited {}: {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    std::fs::rename(&part, &output)?;
    Ok(output)
}

/// What the sound thread has told the picture so far.
#[derive(Clone, Copy, Debug)]
pub enum AudioSync {
    /// The device is not playing yet.
    Waiting,
    /// `played` seconds of sound had reached the speaker at `at`. Only the
    /// Windows sound thread reports it.
    #[cfg_attr(not(windows), allow(dead_code))]
    Playing { played: Duration, at: Instant },
    /// No sound for this run: the wall clock leads.
    Absent,
}

/// How long the picture waits on its first frame for sound that never starts.
const AUDIO_GRACE: Duration = Duration::from_millis(500);

/// Playback position: the pipeline's start plus however far the master clock
/// has moved since.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub start: Duration,
    /// When the first frame was shown; the wall clock counts from here.
    pub first_frame: Option<Instant>,
}

impl Clock {
    pub fn now(&self, sync: AudioSync, now: Instant) -> Duration {
        let wall = self
            .first_frame
            .map(|first| now.saturating_duration_since(first))
            .unwrap_or_default();
        self.start
            + match sync {
                AudioSync::Playing { played, at } => played + now.saturating_duration_since(at),
                AudioSync::Absent => wall,
                AudioSync::Waiting if wall > AUDIO_GRACE => wall,
                AudioSync::Waiting => Duration::ZERO,
            }
    }
}

/// Frames in, the newest one that is due out. A frame the clock has already
/// passed is skipped unseen, so a slow tick drops frames instead of lagging.
pub struct Pacer<T> {
    pending: Option<(Duration, T)>,
    pub ended: bool,
}

impl<T> Default for Pacer<T> {
    fn default() -> Self {
        Self {
            pending: None,
            ended: false,
        }
    }
}

impl<T> Pacer<T> {
    pub fn due(
        &mut self,
        now: Duration,
        mut next: impl FnMut() -> Result<(Duration, T), TryRecvError>,
    ) -> Option<T> {
        let mut shown = None;
        loop {
            if self.pending.is_none() {
                match next() {
                    Ok(frame) => self.pending = Some(frame),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.ended = true;
                        break;
                    }
                }
            }
            match self.pending.take() {
                Some((pts, frame)) if pts <= now => shown = Some(frame),
                later => {
                    self.pending = later;
                    break;
                }
            }
        }
        shown
    }
}

/// What one UI tick gets from the player.
pub struct Tick {
    pub frame: Option<Arc<RenderImage>>,
    pub position: Duration,
    /// The picture has run out: the last frame is already out.
    pub ended: bool,
}

/// Decoded frames waiting for the UI. Two is enough to cover a late tick and
/// keeps the memory at two frames of the window's size.
const QUEUE: usize = 2;

type VideoFrame = (Duration, Arc<RenderImage>);

/// One run of playback from `start`. Dropping it stops everything it started.
pub struct Player {
    frames: Receiver<VideoFrame>,
    pacer: Pacer<Arc<RenderImage>>,
    clock: Clock,
    sync: Arc<Mutex<AudioSync>>,
    stop: Arc<AtomicBool>,
    children: Vec<Child>,
    threads: Vec<JoinHandle<()>>,
}

impl Player {
    /// Spawn the decoders. `size` is the decode size from [`fit`].
    pub fn start(
        source: &Path,
        probe: &Probe,
        start: Duration,
        size: (u32, u32),
    ) -> anyhow::Result<Self> {
        let (width, height) = size;
        let seek = format!("{:.3}", start.as_secs_f64());
        let mut video = ffmpeg()?;
        video
            .args([
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-ss",
                &seek,
                "-i",
            ])
            .arg(source)
            .args(["-an", "-sn", "-vf"])
            .arg(format!(
                "fps={},scale={width}:{height}:flags=bilinear",
                probe.fps
            ))
            .args(["-pix_fmt", "bgra", "-f", "rawvideo", "pipe:1"]);
        let mut player = Self {
            frames: mpsc::sync_channel(0).1,
            pacer: Pacer::default(),
            clock: Clock {
                start,
                first_frame: None,
            },
            sync: Arc::new(Mutex::new(AudioSync::Absent)),
            stop: Arc::new(AtomicBool::new(false)),
            children: Vec::new(),
            threads: Vec::new(),
        };
        let pipe = player.spawn(video)?;
        let (sender, frames) = mpsc::sync_channel(QUEUE);
        player.frames = frames;
        let fps = probe.fps;
        player.threads.push(std::thread::spawn(move || {
            read_frames(pipe, width, height, start, fps, |frame| {
                sender.send(frame).is_ok()
            });
        }));

        if probe.audio && cfg!(windows) {
            let mut audio = ffmpeg()?;
            audio
                .args([
                    "-hide_banner",
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-ss",
                    &seek,
                    "-i",
                ])
                .arg(source)
                .args(["-vn", "-sn", "-ac", "2", "-ar"])
                .arg(wasapi::RATE.to_string())
                .args(["-f", "f32le", "pipe:1"]);
            let pipe = player.spawn(audio)?;
            *lock(&player.sync) = AudioSync::Waiting;
            let (sync, stop) = (player.sync.clone(), player.stop.clone());
            player.threads.push(std::thread::spawn(move || {
                wasapi::play(pipe, &sync, &stop);
            }));
        }
        Ok(player)
    }

    fn spawn(&mut self, mut command: Command) -> anyhow::Result<ChildStdout> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let pipe = child.stdout.take().expect("stdout is piped");
        self.children.push(child);
        Ok(pipe)
    }

    pub fn tick(&mut self, now: Instant) -> Tick {
        let position = self.clock.now(*lock(&self.sync), now);
        let frames = &self.frames;
        let frame = self.pacer.due(position, || frames.try_recv());
        if frame.is_some() && self.clock.first_frame.is_none() {
            self.clock.first_frame = Some(now);
        }
        Tick {
            frame,
            position,
            ended: self.pacer.ended,
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Killing FFmpeg ends both pipes, and dropping the receiver ends a
        // reader blocked on a full queue, so every join below returns.
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        drop(std::mem::replace(&mut self.frames, mpsc::sync_channel(0).1));
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// FFmpeg, without the console window it would flash over the app.
fn ffmpeg() -> anyhow::Result<Command> {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = Command::new(rapidcap_capture::ffmpeg_path()?);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    Ok(command)
}

fn lock(sync: &Mutex<AudioSync>) -> std::sync::MutexGuard<'_, AudioSync> {
    sync.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Cut the raw BGRA stream into frames until it ends or `send` refuses one.
/// GPUI's `RenderImage` is BGRA already, so the bytes go in untouched.
fn read_frames(
    mut pipe: impl Read,
    width: u32,
    height: u32,
    start: Duration,
    fps: f64,
    mut send: impl FnMut(VideoFrame) -> bool,
) -> usize {
    let bytes = width as usize * height as usize * 4;
    let mut index = 0;
    loop {
        let mut buffer = vec![0; bytes];
        if pipe.read_exact(&mut buffer).is_err() {
            return index;
        }
        let Some(image) = RgbaImage::from_raw(width, height, buffer) else {
            return index;
        };
        let pts = start + Duration::from_secs_f64(index as f64 / fps);
        if !send((pts, Arc::new(RenderImage::new(vec![Frame::new(image)])))) {
            return index;
        }
        index += 1;
    }
}

/// Sound actually heard, out of the device clock. When FFmpeg falls behind,
/// the device plays silence and its clock runs past every sample `written`;
/// that excess goes into `silence` and comes off every reading after it, so
/// the picture waits for the sound instead of running ahead of it.
#[cfg_attr(not(windows), allow(dead_code))]
fn heard(device: Duration, written: Duration, silence: &mut Duration) -> Duration {
    let heard = device.saturating_sub(*silence);
    if heard > written {
        *silence += heard - written;
        return written;
    }
    heard
}

#[cfg(windows)]
mod wasapi {
    use std::io::Read;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioClock, IAudioRenderClient,
        IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };

    use super::{AudioSync, lock};

    pub const RATE: u32 = 48_000;
    /// Two channels of 32-bit float.
    const FRAME: usize = 8;
    /// The device buffer, in 100 ns units: 100 ms.
    const BUFFER: i64 = 1_000_000;
    /// `WAVE_FORMAT_IEEE_FLOAT`, which lives behind another `windows` feature.
    const FLOAT: u16 = 3;

    pub fn play(pcm: impl Read, sync: &Mutex<AudioSync>, stop: &AtomicBool) {
        // SAFETY: paired with the uninitialise below on this same thread, and
        // every COM object is dropped inside `render` before it.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if let Err(error) = render(pcm, sync, stop) {
            tracing::warn!(%error, "preview audio");
        }
        // A run that never reached the speaker lets the picture go on its own.
        let mut state = lock(sync);
        if matches!(*state, AudioSync::Waiting) {
            *state = AudioSync::Absent;
        }
        drop(state);
        if com.is_ok() {
            // SAFETY: matches the successful initialise above.
            unsafe { CoUninitialize() };
        }
    }

    fn render(
        mut pcm: impl Read,
        sync: &Mutex<AudioSync>,
        stop: &AtomicBool,
    ) -> windows::core::Result<()> {
        // SAFETY: plain WASAPI calls on objects this function owns; the one
        // raw write stays inside the `frames` the device just handed out.
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: FLOAT,
                nChannels: 2,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * FRAME as u32,
                nBlockAlign: FRAME as u16,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER,
                0,
                &format,
                None,
            )?;
            let capacity = client.GetBufferSize()?;
            let renderer: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            let frequency = clock.GetFrequency()?.max(1);
            let (mut started, mut eof) = (false, false);
            let (mut written, mut silence) = (0u64, Duration::ZERO);
            let mut bytes = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                // Measured before this round's write, so a device that ran dry
                // shows as having played past everything written so far.
                if started {
                    let mut position = 0;
                    clock.GetPosition(&mut position, None)?;
                    let device = Duration::from_secs_f64(position as f64 / frequency as f64);
                    let sent = Duration::from_secs_f64(written as f64 / f64::from(RATE));
                    *lock(sync) = AudioSync::Playing {
                        played: super::heard(device, sent, &mut silence),
                        at: Instant::now(),
                    };
                    if eof && client.GetCurrentPadding()? == 0 {
                        break;
                    }
                }
                let free = capacity.saturating_sub(client.GetCurrentPadding()?) as usize;
                if !eof && free > 0 {
                    bytes.resize(free * FRAME, 0);
                    let read = read_full(&mut pcm, &mut bytes);
                    eof = read < bytes.len();
                    let frames = read / FRAME;
                    if frames > 0 {
                        let target = renderer.GetBuffer(frames as u32)?;
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target, frames * FRAME);
                        renderer.ReleaseBuffer(frames as u32, 0)?;
                        written += frames as u64;
                    }
                }
                if !started {
                    client.Start()?;
                    started = true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = client.Stop();
        }
        Ok(())
    }

    /// Fill `buffer` unless the stream ends first; the count read.
    fn read_full(pipe: &mut impl Read, buffer: &mut [u8]) -> usize {
        let mut filled = 0;
        while filled < buffer.len() {
            match pipe.read(&mut buffer[filled..]) {
                Ok(0) | Err(_) => break,
                Ok(read) => filled += read,
            }
        }
        filled
    }
}

#[cfg(not(windows))]
mod wasapi {
    pub const RATE: u32 = 48_000;

    pub fn play(
        _: impl std::io::Read,
        _: &std::sync::Mutex<super::AudioSync>,
        _: &std::sync::atomic::AtomicBool,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_clock_shows_tenths_rounded_down() {
        assert_eq!(trim_clock(Duration::from_millis(2_190)), "00:02.1");
        assert_eq!(trim_clock(Duration::from_millis(74_800)), "01:14.8");
        assert_eq!(trim_clock(Duration::from_secs(3_661)), "1:01:01.0");
    }

    #[test]
    fn trimmed_path_never_overwrites_an_earlier_trim() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("clip.mp4");
        assert_eq!(trimmed_path(&source), dir.path().join("clip-trimmed.mp4"));
        std::fs::write(dir.path().join("clip-trimmed.mp4"), b"").unwrap();
        assert_eq!(trimmed_path(&source), dir.path().join("clip-trimmed-2.mp4"));
    }

    #[test]
    fn trim_copies_from_the_start_and_encodes_otherwise() {
        let join = |args: Vec<OsString>| {
            args.iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let (src, out) = (Path::new("a.mp4"), Path::new("a.part"));
        let head = join(trim_args(
            src,
            out,
            Duration::ZERO,
            Duration::from_millis(14_800),
        ));
        assert!(head.contains("-to 14.800 -i a.mp4 -c copy"), "{head}");
        assert!(!head.contains("-ss"), "{head}");

        let middle = join(trim_args(
            src,
            out,
            Duration::from_millis(2_100),
            Duration::from_secs(5),
        ));
        assert!(middle.contains("-ss 2.100 -to 5.000 -i a.mp4"), "{middle}");
        assert!(middle.contains("-c:v h264_nvenc"), "{middle}");
        assert!(middle.ends_with("-f mp4 -y a.part"), "{middle}");

        let gif = join(trim_args(
            Path::new("a.GIF"),
            out,
            Duration::from_secs(1),
            Duration::from_secs(2),
        ));
        assert!(
            gif.contains("palettegen") && gif.contains("-f gif"),
            "{gif}"
        );
        assert!(!gif.contains("copy"), "{gif}");
    }

    const STDERR: &str = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'a.mp4':
  Duration: 00:01:23.45, start: 0.000000, bitrate: 5100 kb/s
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709, progressive), 2560x1440 [SAR 1:1 DAR 16:9], 5021 kb/s, 30 fps, 30 tbr, 15360 tbn (default)
  Stream #0:1[0x2](und): Audio: aac (LC) (mp4a / 0x6134706D), 48000 Hz, stereo, fltp, 128 kb/s (default)";

    #[test]
    fn probe_reads_size_rate_length_and_sound() {
        let probe = parse_probe(STDERR).unwrap();
        assert_eq!((probe.width, probe.height), (2560, 1440));
        assert_eq!(probe.fps, 30.0);
        assert_eq!(probe.duration, Duration::from_millis(83_450));
        assert!(probe.audio);

        let silent: String = STDERR.lines().take(3).collect::<Vec<_>>().join("\n");
        let probe = parse_probe(&silent.replace("30 fps", "240 fps")).unwrap();
        assert!(!probe.audio);
        assert_eq!(probe.fps, 60.0, "capped");
        assert_eq!(
            parse_probe(&STDERR.replace(", 30 fps", "")).unwrap().fps,
            30.0
        );
        assert!(parse_probe("no streams").is_none());
    }

    #[test]
    fn fit_shrinks_to_the_view_keeps_aspect_and_never_grows() {
        assert_eq!(fit((3840, 2160), (1920, 1200)), (1920, 1080));
        assert_eq!(fit((3840, 2160), (900, 1000)), (900, 506));
        assert_eq!(fit((1280, 720), (4000, 4000)), (1280, 720));
        assert_eq!(fit((101, 51), (4000, 4000)), (100, 50), "even sides");
        assert_eq!(fit((1920, 1080), (0, 0)), (2, 2));
    }

    #[test]
    fn seek_maps_and_clamps_to_the_bar() {
        let minute = Duration::from_secs(60);
        assert_eq!(
            seek_target(150.0, 100.0, 200.0, minute),
            Duration::from_secs(15)
        );
        assert_eq!(seek_target(0.0, 100.0, 200.0, minute), Duration::ZERO);
        assert_eq!(seek_target(900.0, 100.0, 200.0, minute), minute);
        assert_eq!(seek_target(150.0, 100.0, 0.0, minute), Duration::ZERO);
    }

    #[test]
    fn time_label_floors_elapsed_and_finishes_on_the_total() {
        let total = Duration::from_millis(83_450);
        assert_eq!(time_label(Duration::ZERO, total), "00:00 / 01:24");
        assert_eq!(
            time_label(Duration::from_millis(7_999), total),
            "00:07 / 01:24"
        );
        assert_eq!(time_label(total, total), "01:24 / 01:24");
        assert_eq!(
            time_label(Duration::from_secs(3_725), Duration::from_secs(7_200)),
            "1:02:05 / 2:00:00"
        );
    }

    #[test]
    fn clock_follows_audio_then_wall_and_holds_for_late_sound() {
        let t0 = Instant::now();
        let start = Duration::from_secs(10);
        let ms = Duration::from_millis;
        let mut clock = Clock {
            start,
            first_frame: None,
        };
        assert_eq!(clock.now(AudioSync::Absent, t0), start);
        clock.first_frame = Some(t0);
        assert_eq!(clock.now(AudioSync::Absent, t0 + ms(40)), start + ms(40));
        assert_eq!(
            clock.now(AudioSync::Waiting, t0 + ms(300)),
            start,
            "holds for sound"
        );
        assert_eq!(
            clock.now(AudioSync::Waiting, t0 + ms(800)),
            start + ms(800),
            "gives up"
        );
        let sync = AudioSync::Playing {
            played: ms(1000),
            at: t0 + ms(900),
        };
        assert_eq!(
            clock.now(sync, t0 + ms(950)),
            start + ms(1050),
            "audio leads"
        );
    }

    #[test]
    fn silence_from_an_underrun_comes_off_the_audio_clock() {
        let ms = Duration::from_millis;
        let mut silence = Duration::ZERO;
        assert_eq!(heard(ms(1000), ms(1100), &mut silence), ms(1000));
        assert_eq!(heard(ms(1300), ms(1100), &mut silence), ms(1100), "ran dry");
        assert_eq!(silence, ms(200));
        assert_eq!(
            heard(ms(1500), ms(1600), &mut silence),
            ms(1300),
            "200 ms behind"
        );
    }

    #[test]
    fn pacer_shows_the_newest_due_frame_and_reports_the_end() {
        let ms = Duration::from_millis;
        let (sender, receiver) = mpsc::sync_channel(8);
        for (index, pts) in [0, 33, 66, 100].into_iter().enumerate() {
            sender.send((ms(pts), index)).unwrap();
        }
        let mut pacer = Pacer::default();
        assert_eq!(pacer.due(ms(0), || receiver.try_recv()), Some(0));
        assert_eq!(
            pacer.due(ms(10), || receiver.try_recv()),
            None,
            "33 not due"
        );
        assert_eq!(
            pacer.due(ms(70), || receiver.try_recv()),
            Some(2),
            "33 skipped"
        );
        assert!(!pacer.ended);
        drop(sender);
        assert_eq!(pacer.due(ms(200), || receiver.try_recv()), Some(3));
        assert_eq!(pacer.due(ms(300), || receiver.try_recv()), None);
        assert!(pacer.ended);
    }

    #[test]
    fn frames_are_cut_from_the_pipe_with_their_times() {
        let bytes = [7u8; 2 * 2 * 4 * 3 + 5];
        let mut got = Vec::new();
        let count = read_frames(
            &bytes[..],
            2,
            2,
            Duration::from_secs(1),
            4.0,
            |(pts, image)| {
                got.push((pts, image.size(0)));
                true
            },
        );
        assert_eq!(count, 3, "the partial tail is not a frame");
        assert_eq!(got[2].0, Duration::from_millis(1500));
    }

    /// Needs the bundled FFmpeg (`assets/ffmpeg/bin`) or one on `PATH`.
    #[test]
    #[cfg(windows)]
    #[ignore = "spawns ffmpeg"]
    fn ffmpeg_pipe_decodes_a_test_clip_and_stops_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("clip.mp4");
        let status = ffmpeg()
            .unwrap()
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=640x360:rate=30:duration=2")
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-shortest",
            ])
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&clip)
            .status()
            .unwrap();
        assert!(status.success());

        let probe = probe(&clip).unwrap();
        assert_eq!((probe.width, probe.height), (640, 360));
        assert!(probe.audio);
        let size = fit((probe.width, probe.height), (320, 320));
        let player = Player::start(
            &clip,
            &Probe {
                audio: false,
                ..probe
            },
            Duration::from_secs(1),
            size,
        )
        .unwrap();
        let mut frames = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while frames.len() < 10 && Instant::now() < deadline {
            if let Ok(frame) = player.frames.recv_timeout(Duration::from_secs(5)) {
                frames.push(frame);
            }
        }
        assert_eq!(frames.len(), 10);
        assert_eq!(frames[0].0, Duration::from_secs(1), "starts at the seek");
        assert_eq!(frames[0].1.size(0), gpui::size(320.into(), 180.into()));
        let pid = player.children[0].id();
        drop(player);
        let still_running = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
            .unwrap_or(false);
        assert!(!still_running, "ffmpeg {pid} outlived the player");
    }

    /// One frame through `Player::start` carries a real picture, not black.
    /// `RAPIDCAP_PLAYER_CLIP` swaps in a user clip to check that one too.
    #[test]
    #[cfg(windows)]
    #[ignore = "spawns ffmpeg"]
    fn ffmpeg_frame_has_visible_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let clip = match std::env::var_os("RAPIDCAP_PLAYER_CLIP") {
            Some(clip) => std::path::PathBuf::from(clip),
            None => {
                let clip = dir.path().join("clip.mp4");
                let status = ffmpeg()
                    .unwrap()
                    .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
                    .arg("testsrc=size=1280x720:rate=30:duration=2")
                    .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
                    .arg(&clip)
                    .status()
                    .unwrap();
                assert!(status.success());
                clip
            }
        };
        let probe = probe(&clip).unwrap();
        let size = fit((probe.width, probe.height), (1920, 1080));
        let player = Player::start(
            &clip,
            &Probe {
                audio: false,
                ..probe
            },
            Duration::from_secs(1),
            size,
        )
        .unwrap();
        let (_, frame) = player.frames.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(frame.size(0), gpui::size(size.0.into(), size.1.into()));
        let bytes = frame.as_bytes(0).unwrap();
        assert_eq!(bytes.len(), size.0 as usize * size.1 as usize * 4);
        assert!(bytes.chunks(4).all(|pixel| pixel[3] == 255), "opaque");
        assert!(
            bytes.chunks(4).any(|pixel| pixel[..3] != [0, 0, 0]),
            "not black"
        );
        assert!(
            bytes.chunks(4).any(|pixel| pixel != &bytes[..4]),
            "not flat"
        );
    }
}
