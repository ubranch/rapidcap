//! Cut a recording to `from..to` with FFmpeg, shared by the Windows player
//! and the macOS preview (through ffi).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::ffmpeg_path;

/// Encoder and quality flags for a cut that does not start on a keyframe:
/// the same hardware encoder the recorder uses on each platform.
#[cfg(not(target_os = "macos"))]
const REENCODE: [&str; 5] = ["h264_nvenc", "-preset", "p7", "-cq", "19"];
#[cfg(target_os = "macos")]
const REENCODE: [&str; 5] = ["h264_videotoolbox", "-q:v", "65", "-allow_sw", "1"];

/// A trim's final name and the `.part` file reserved for it.
///
/// `clip-trimmed.mp4` beside `source`, or `clip-trimmed-2.mp4` and up. The
/// `.part` is created with `create_new`, so two trims running at once (a
/// preview closed and reopened mid-trim) never share a file: the second one
/// finds the first's `.part` taken and moves on to the next number. A name
/// whose final file exists is skipped too, so an earlier trim is never
/// overwritten.
pub fn reserve_trimmed(source: &Path) -> std::io::Result<(PathBuf, PathBuf)> {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let ext = source.extension().unwrap_or_default().to_string_lossy();
    let dir = source.parent().unwrap_or(Path::new(""));
    for n in 1..10_000 {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let output = dir.join(format!("{stem}-trimmed{suffix}.{ext}"));
        if output.exists() {
            continue;
        }
        let part = output.with_extension(format!("{ext}.part"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
        {
            Ok(_) => return Ok((output, part)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::other("no unused trim name"))
}

/// `-ss`/`-to`/`-i` for the cut, shared by every pass.
fn cut_input(source: &Path, from: Duration, to: Duration) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-hide_banner", "-nostdin", "-loglevel", "error"]
        .map(OsString::from)
        .into();
    if !from.is_zero() {
        args.extend(["-ss".into(), format!("{:.3}", from.as_secs_f64()).into()]);
    }
    args.extend(["-to".into(), format!("{:.3}", to.as_secs_f64()).into()]);
    args.extend(["-i".into(), source.as_os_str().to_owned()]);
    args
}

/// FFmpeg runs, in order, that cut `from..to` out of `source` into `output`.
///
/// An MP4 cut from its very start is one stream copy: the file starts on a
/// keyframe and the end cut needs none, so nothing is decoded. Any other start
/// would snap back to the keyframe before it under `-c copy`, so it is encoded
/// again with the recorder's encoder. A GIF takes two passes, the way the
/// recorder makes one: the palette into `palette`, then the frames mapped onto
/// it. One `split` pass would hold every decoded frame of the cut in memory
/// until `palettegen` finished - gigabytes for a long 1080p GIF.
pub fn trim_passes(
    source: &Path,
    output: &Path,
    palette: &Path,
    from: Duration,
    to: Duration,
) -> Vec<Vec<OsString>> {
    let mut last = cut_input(source, from, to);
    if is_gif(source) {
        let mut first = cut_input(source, from, to);
        first.extend(
            [
                "-vf",
                "palettegen=stats_mode=full:reserve_transparent=0",
                "-update",
                "1",
                "-frames:v",
                "1",
                "-y",
            ]
            .map(OsString::from),
        );
        first.push(palette.as_os_str().to_owned());
        last.extend(["-i".into(), palette.as_os_str().to_owned()]);
        last.extend(
            [
                "-lavfi",
                "[0:v][1:v]paletteuse=dither=sierra2_4a",
                "-f",
                "gif",
                "-y",
            ]
            .map(OsString::from),
        );
        last.push(output.as_os_str().to_owned());
        return vec![first, last];
    }
    let tail: &[&str] = if from.is_zero() {
        &["-c", "copy", "-movflags", "+faststart", "-f", "mp4"]
    } else {
        &[
            "-c:v",
            REENCODE[0],
            REENCODE[1],
            REENCODE[2],
            REENCODE[3],
            REENCODE[4],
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
    last.extend(tail.iter().map(OsString::from));
    last.extend(["-y".into(), output.as_os_str().to_owned()]);
    vec![last]
}

fn is_gif(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"))
}

/// Write `from..to` of `source` to a new file beside it and return its path.
/// FFmpeg writes the reserved `.part` file, renamed only once it is whole, so
/// the gallery never lists a half-written trim.
pub fn save_trimmed(source: &Path, from: Duration, to: Duration) -> Result<PathBuf, String> {
    if to <= from {
        return Err("the trim is empty".into());
    }
    let ffmpeg = ffmpeg_path().map_err(|error| error.to_string())?;
    let (output, part) = reserve_trimmed(source).map_err(|error| error.to_string())?;
    let palette = part.with_extension("palette.png");
    let result = run_passes(&ffmpeg, &trim_passes(source, &part, &palette, from, to));
    let _ = std::fs::remove_file(&palette);
    if let Err(error) =
        result.and_then(|()| std::fs::rename(&part, &output).map_err(|error| error.to_string()))
    {
        let _ = std::fs::remove_file(&part);
        return Err(error);
    }
    Ok(output)
}

fn run_passes(ffmpeg: &Path, passes: &[Vec<OsString>]) -> Result<(), String> {
    for args in passes {
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut command = Command::new(ffmpeg);
        // No console window flashing over the app.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        let result = command
            .args(args)
            .stdout(Stdio::null())
            .output()
            .map_err(|error| error.to_string())?;
        if !result.status.success() {
            return Err(format!(
                "FFmpeg exited {}: {}",
                result.status,
                String::from_utf8_lossy(&result.stderr).trim()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_trim_reserves_its_own_name_and_part() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("clip.mp4");
        let (first, first_part) = reserve_trimmed(&source).unwrap();
        assert_eq!(first, dir.path().join("clip-trimmed.mp4"));
        assert_eq!(first_part, dir.path().join("clip-trimmed.mp4.part"));
        assert!(first_part.is_file());
        // A second trim while the first still runs gets its own pair.
        let (second, second_part) = reserve_trimmed(&source).unwrap();
        assert_eq!(second, dir.path().join("clip-trimmed-2.mp4"));
        assert_ne!(first_part, second_part);
        // A finished earlier trim is never the target again.
        std::fs::remove_file(&first_part).unwrap();
        std::fs::write(&first, b"done").unwrap();
        let (third, _) = reserve_trimmed(&source).unwrap();
        assert_eq!(third, dir.path().join("clip-trimmed-3.mp4"));
    }

    fn join(args: &[OsString]) -> String {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn trim_copies_from_the_start_and_encodes_otherwise() {
        let (src, out, pal) = (Path::new("a.mp4"), Path::new("a.part"), Path::new("p.png"));
        let head = trim_passes(src, out, pal, Duration::ZERO, Duration::from_millis(14_800));
        assert_eq!(head.len(), 1);
        let head = join(&head[0]);
        assert!(head.contains("-to 14.800 -i a.mp4 -c copy"), "{head}");
        assert!(!head.contains("-ss"), "{head}");

        let middle = trim_passes(
            src,
            out,
            pal,
            Duration::from_millis(2_100),
            Duration::from_secs(5),
        );
        let middle = join(&middle[0]);
        assert!(middle.contains("-ss 2.100 -to 5.000 -i a.mp4"), "{middle}");
        assert!(
            middle.contains(&format!("-c:v {}", REENCODE[0])),
            "{middle}"
        );
        assert!(middle.ends_with("-f mp4 -y a.part"), "{middle}");
    }

    #[test]
    fn gif_trim_makes_the_palette_in_its_own_pass() {
        let passes = trim_passes(
            Path::new("a.GIF"),
            Path::new("a.part"),
            Path::new("p.png"),
            Duration::from_secs(1),
            Duration::from_secs(2),
        );
        assert_eq!(passes.len(), 2);
        let (palette, frames) = (join(&passes[0]), join(&passes[1]));
        assert!(
            palette.contains("-ss 1.000 -to 2.000 -i a.GIF"),
            "{palette}"
        );
        assert!(
            palette.contains("palettegen") && palette.ends_with("-y p.png"),
            "{palette}"
        );
        assert!(frames.contains("-i a.GIF -i p.png"), "{frames}");
        assert!(
            frames.contains("paletteuse") && frames.ends_with("-f gif -y a.part"),
            "{frames}"
        );
        // No single-pass split buffering every frame.
        assert!(!palette.contains("split") && !frames.contains("split"));
    }
}
