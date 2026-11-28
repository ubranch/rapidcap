//! System audio on Windows: WASAPI loopback of the default playback device,
//! handed to FFmpeg as raw PCM through a named pipe.
//!
//! FFmpeg has no WASAPI input of its own, and the DirectShow route needed a
//! virtual driver most machines do not have. stdin is taken - it carries the
//! "q" that finishes a segment - so the samples go through a pipe that FFmpeg
//! opens like a file.
//!
//! One `Loopback` serves one segment. Pause ends it with the FFmpeg run, and
//! resume starts a fresh one, so the paused stretch never reaches the file.

use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::windows::io::FromRawHandle,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE},
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
            AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient,
            IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
        },
        Storage::FileSystem::PIPE_ACCESS_OUTBOUND,
        System::{
            Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
            Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT},
        },
    },
    core::HSTRING,
};

use super::{RecordingError, recording_error};

/// The format WASAPI is asked to convert the mix into, whatever the device
/// runs at, so the FFmpeg input options never depend on the machine.
pub(super) const SAMPLE_RATE: u32 = 48_000;
pub(super) const CHANNELS: u16 = 2;
/// FFmpeg's name for interleaved 32-bit float, the format above.
pub(super) const SAMPLE_FORMAT: &str = "f32le";
const FRAME_BYTES: usize = CHANNELS as usize * 4;

/// How far the samples may fall behind the wall clock before silence fills
/// the gap. WASAPI loopback delivers nothing while nothing plays, and the
/// video keeps running, so without the fill every quiet stretch would pull
/// the sound earlier against the picture.
const MAX_LAG: Duration = Duration::from_millis(100);

pub(super) struct Loopback {
    pipe: String,
    stop: Arc<AtomicBool>,
    connected: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Loopback {
    /// Open the default playback device for loopback and create the pipe.
    /// Returns once both exist, so FFmpeg can be started on the pipe at once.
    /// Samples start flowing when FFmpeg opens it: that moment is time zero
    /// for the audio, as it is for `ddagrab` starting in the same run.
    pub(super) fn start() -> Result<Self, RecordingError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let pipe = format!(
            r"\\.\pipe\rapidcap-loopback-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let stop = Arc::new(AtomicBool::new(false));
        let connected = Arc::new(AtomicBool::new(false));
        let (ready, ready_rx) = mpsc::channel();
        let thread = {
            let (pipe, stop, connected) = (pipe.clone(), stop.clone(), connected.clone());
            thread::spawn(move || run(&pipe, &stop, &connected, ready))
        };
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                pipe,
                stop,
                connected,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(RecordingError("system audio capture thread died".into()))
            }
        }
    }

    /// The path FFmpeg reads the PCM from.
    pub(super) fn pipe(&self) -> &str {
        &self.pipe
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // A pipe nobody opened still has the thread parked in ConnectNamedPipe;
        // connecting as the client is what lets it see the stop flag.
        if !self.connected.load(Ordering::SeqCst) {
            let _ = OpenOptions::new().read(true).open(&self.pipe);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    pipe: &str,
    stop: &AtomicBool,
    connected: &AtomicBool,
    ready: mpsc::Sender<Result<(), RecordingError>>,
) {
    let opened = unsafe { open(pipe) };
    let (client, capture, mut out) = match opened {
        Ok(parts) => parts,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let connect = unsafe { ConnectNamedPipe(windows::Win32::Foundation::HANDLE(raw(&out)), None) };
    if let Err(error) = connect
        && error.code() != ERROR_PIPE_CONNECTED.to_hresult()
    {
        return;
    }
    connected.store(true, Ordering::SeqCst);
    if stop.load(Ordering::SeqCst) || unsafe { client.Start() }.is_err() {
        return;
    }
    let started = Instant::now();
    let mut written: u64 = 0;
    let mut silence = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(10));
        if pump(&capture, &mut out, &mut written, &mut silence).is_err() {
            break;
        }
        let due = frames_due(started.elapsed());
        if due.saturating_sub(written) > frames_due(MAX_LAG) {
            let gap = (due - written) as usize;
            silence.resize(gap * FRAME_BYTES, 0);
            if out.write_all(&silence).is_err() {
                break;
            }
            written = due;
        }
    }
    let _ = unsafe { client.Stop() };
}

/// Every packet WASAPI has ready, written to the pipe.
fn pump(
    capture: &IAudioCaptureClient,
    out: &mut File,
    written: &mut u64,
    silence: &mut Vec<u8>,
) -> Result<(), RecordingError> {
    loop {
        let size = unsafe { capture.GetNextPacketSize() }.map_err(recording_error)?;
        if size == 0 {
            return Ok(());
        }
        let mut data = std::ptr::null_mut();
        let mut frames = 0;
        let mut flags = 0;
        unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
            .map_err(recording_error)?;
        let bytes = frames as usize * FRAME_BYTES;
        let result = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
            silence.resize(bytes, 0);
            out.write_all(silence)
        } else {
            out.write_all(unsafe { std::slice::from_raw_parts(data, bytes) })
        };
        unsafe { capture.ReleaseBuffer(frames) }.map_err(recording_error)?;
        result.map_err(recording_error)?;
        *written += u64::from(frames);
    }
}

fn frames_due(elapsed: Duration) -> u64 {
    (elapsed.as_secs_f64() * f64::from(SAMPLE_RATE)) as u64
}

fn raw(file: &File) -> *mut std::ffi::c_void {
    use std::os::windows::io::AsRawHandle;
    file.as_raw_handle()
}

unsafe fn open(pipe: &str) -> Result<(IAudioClient, IAudioCaptureClient, File), RecordingError> {
    unsafe {
        // S_FALSE when this thread already has COM is fine; it is a new thread.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(recording_error)?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|error| {
                RecordingError(format!("no playback device for system audio: {error}"))
            })?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(recording_error)?;
        let format = WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: CHANNELS,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * FRAME_BYTES as u32,
            nBlockAlign: FRAME_BYTES as u16,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                // 200 ms of buffer in 100 ns units; drained every 10 ms.
                2_000_000,
                0,
                &format,
                None,
            )
            .map_err(recording_error)?;
        let capture: IAudioCaptureClient = client.GetService().map_err(recording_error)?;
        let handle = CreateNamedPipeW(
            &HSTRING::from(pipe),
            PIPE_ACCESS_OUTBOUND,
            PIPE_TYPE_BYTE | PIPE_WAIT,
            1,
            1 << 20,
            0,
            0,
            None,
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(recording_error(windows::core::Error::from_win32()));
        }
        Ok((client, capture, File::from_raw_handle(handle.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_is_owed_in_whole_frames_of_wall_time() {
        assert_eq!(frames_due(Duration::from_secs(2)), 96_000);
        assert_eq!(frames_due(MAX_LAG), 4_800);
    }

    /// Needs a playback device; run with `cargo test -- --ignored`.
    #[test]
    #[ignore = "requires an audio render device"]
    fn loopback_streams_wall_time_of_pcm_into_the_pipe() {
        let loopback = Loopback::start().expect("loopback starts");
        let mut reader = OpenOptions::new().read(true).open(loopback.pipe()).unwrap();
        let mut buffer = vec![0u8; FRAME_BYTES * SAMPLE_RATE as usize];
        // A second of audio arrives in about a second, sound or not.
        std::io::Read::read_exact(&mut reader, &mut buffer).unwrap();
        drop(reader);
        drop(loopback);
    }
}

#[cfg(test)]
mod ffmpeg_tests {
    use std::process::Command;

    use super::*;

    /// FFmpeg reads the pipe with the same input options the recorder uses
    /// and encodes about as much AAC as wall time passed.
    #[test]
    #[ignore = "requires an audio render device and FFmpeg"]
    fn ffmpeg_encodes_the_loopback_pipe_as_aac() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("loopback.m4a");
        let loopback = Loopback::start().unwrap();
        let status = Command::new(super::super::ffmpeg_path().unwrap())
            .args(["-hide_banner", "-loglevel", "error", "-f", SAMPLE_FORMAT])
            .args(["-ar", &SAMPLE_RATE.to_string(), "-ch_layout", "stereo"])
            .args(["-i", loopback.pipe(), "-t", "2", "-c:a", "aac", "-y"])
            .arg(&output)
            .status()
            .unwrap();
        drop(loopback);
        assert!(status.success());
        let seconds = super::super::media_duration(&super::super::ffmpeg_path().unwrap(), &output)
            .unwrap()
            .as_secs_f64();
        assert!((1.9..2.2).contains(&seconds), "{seconds}");
    }
}
