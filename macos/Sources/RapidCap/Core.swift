// Swift face of the Rust capture core (crates/ffi).
//
// Every call answers JSON; this file is the only place that knows it. The
// settings structs mirror `rapidcap_capture::Settings` field for field, because
// the Rust loader rejects unknown keys and the file is shared with Windows.

import CRapidCap
import Foundation

struct ScreenshotSettings: Codable, Equatable {
    var png_to_jpeg_threshold_bytes: Int
    var jpeg_quality: Int
    var copy_to_clipboard: Bool
    /// Esc in the preview copies the picture, then closes.
    var copy_on_esc: Bool
    /// Delay before a still is taken: 0 (Off, instant), 3, 5 or 10. Apart
    /// from the top-level `countdown_seconds`, which is for recordings only.
    var countdown_seconds: Int = 0

    init(png_to_jpeg_threshold_bytes: Int, jpeg_quality: Int, copy_to_clipboard: Bool, copy_on_esc: Bool,
         countdown_seconds: Int = 0) {
        self.png_to_jpeg_threshold_bytes = png_to_jpeg_threshold_bytes
        self.jpeg_quality = jpeg_quality
        self.copy_to_clipboard = copy_to_clipboard
        self.copy_on_esc = copy_on_esc
        self.countdown_seconds = countdown_seconds
    }

    /// A file from before the delay existed has no key for it: Off.
    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        png_to_jpeg_threshold_bytes = try container.decode(Int.self, forKey: .png_to_jpeg_threshold_bytes)
        jpeg_quality = try container.decode(Int.self, forKey: .jpeg_quality)
        copy_to_clipboard = try container.decode(Bool.self, forKey: .copy_to_clipboard)
        copy_on_esc = try container.decode(Bool.self, forKey: .copy_on_esc)
        countdown_seconds = try container.decodeIfPresent(Int.self, forKey: .countdown_seconds) ?? 0
    }
}

/// The last region shot, for Repeat area: display-local device pixels on the
/// display named by `display`, a `CGDirectDisplayID` in decimal.
struct LastRegion: Codable, Equatable {
    var display: String
    var x: Int32
    var y: Int32
    var width: UInt32
    var height: UInt32
}

struct VideoSettings: Codable, Equatable {
    var fps: Int
    var bitrate: Int
    var preset: String
    var tune: String
}

struct AudioSettings: Codable, Equatable {
    var enabled: Bool
    var microphone: String?
    var bitrate: Int
    var channels: Int
}

struct GifSettings: Codable, Equatable {
    var fps: Int
    var palette_stats_mode: String
    var dither: String
}

struct Settings: Codable, Equatable {
    var schema_version: Int
    var screenshot: ScreenshotSettings
    var video: VideoSettings
    var audio: AudioSettings
    var gif: GifSettings
    var countdown_seconds: Int
    var hide_panel_while_capturing: Bool
    /// Rings at each click while recording; absent in older files reads as off.
    var show_clicks: Bool = false
    var last_region: LastRegion?

    // `microphone: null` has to be written out, not dropped: the Rust side
    // reads a missing key and a null the same way, but an explicit null keeps
    // the file diff-stable against what the Windows app writes.
    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(schema_version, forKey: .schema_version)
        try container.encode(screenshot, forKey: .screenshot)
        try container.encode(video, forKey: .video)
        try container.encode(audio, forKey: .audio)
        try container.encode(gif, forKey: .gif)
        try container.encode(countdown_seconds, forKey: .countdown_seconds)
        try container.encode(hide_panel_while_capturing, forKey: .hide_panel_while_capturing)
        try container.encode(show_clicks, forKey: .show_clicks)
        try container.encodeIfPresent(last_region, forKey: .last_region)
    }
}

extension AudioSettings {
    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(enabled, forKey: .enabled)
        try container.encode(microphone, forKey: .microphone)
        try container.encode(bitrate, forKey: .bitrate)
        try container.encode(channels, forKey: .channels)
    }
}

struct Paths: Codable {
    var capture_root: String
    var settings_file: String
    var temp_dir: String
    var thumb_dir: String
}

struct CoreError: Error, LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

/// A region in global Core Graphics device pixels, which is what the core's
/// `PhysicalRegion` means on macOS: top-left origin on the main display,
/// times its backing scale.
struct PixelRect: Equatable, Sendable {
    var x: Int32
    var y: Int32
    var width: UInt32
    var height: UInt32
}

enum Core {
    private static func take(_ pointer: UnsafeMutablePointer<CChar>?) -> [String: Any] {
        guard let pointer else { return ["error": String(localized: "the capture core returned nothing")] }
        defer { rc_free(pointer) }
        let data = Data(String(cString: pointer).utf8)
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
            ?? ["error": String(localized: "the capture core returned unreadable JSON")]
    }

    private static func check(_ answer: [String: Any]) throws -> [String: Any] {
        if let message = answer["error"] as? String { throw CoreError(message: message) }
        return answer
    }

    private static func decode<T: Decodable>(_ type: T.Type, _ value: Any?) throws -> T {
        let data = try JSONSerialization.data(withJSONObject: value ?? NSNull())
        return try JSONDecoder().decode(type, from: data)
    }

    static func load() throws -> (Settings, Paths, String) {
        let answer = try check(take(rc_load()))
        return (
            try decode(Settings.self, answer["settings"]),
            try decode(Paths.self, answer["paths"]),
            // The app's own version; the core crate's lags behind the bundle.
            Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
                ?? answer["version"] as? String ?? "?"
        )
    }

    static func save(_ settings: Settings) throws {
        let data = try JSONEncoder().encode(settings)
        let text = String(decoding: data, as: UTF8.self)
        _ = try check(take(text.withCString { rc_save_settings($0) }))
    }

    struct Saved: Sendable {
        let path: URL
        let note: String?
    }

    static func screenshot(_ rect: PixelRect, processName: String?) throws -> Saved {
        let answer: [String: Any]
        if let processName {
            answer = take(processName.withCString {
                rc_screenshot(rect.x, rect.y, rect.width, rect.height, $0)
            })
        } else {
            answer = take(rc_screenshot(rect.x, rect.y, rect.width, rect.height, nil))
        }
        let checked = try check(answer)
        return Saved(
            path: URL(fileURLWithPath: checked["path"] as? String ?? ""),
            note: (checked["clipboard_error"] as? String).map { String(localized: "not copied: \($0)") }
        )
    }

    /// Make a still of one display the source of the next screenshot: the
    /// file then holds exactly the pixels the overlay showed.
    static func holdFrozen(_ frozen: FrozenDisplay) {
        frozen.bytes.withUnsafeBytes { raw in
            let base = raw.bindMemory(to: UInt8.self).baseAddress
            let rect = frozen.pixels
            rc_free(rc_hold_frozen(base, UInt32(frozen.stride), rect.x, rect.y, rect.width, rect.height))
        }
    }

    static func releaseFrozen() { rc_release_frozen() }

    /// Stores the last region and nothing else; the rest of the file stays.
    static func setLastRegion(_ region: LastRegion) throws {
        _ = try check(take(region.display.withCString {
            rc_set_last_region($0, region.x, region.y, region.width, region.height)
        }))
    }

    /// Put the system-audio track into a finished video, in place.
    /// One recorded sound file and its length in seconds.
    struct Track: Sendable {
        let url: URL
        let seconds: Double
    }

    /// Put system audio, the microphone, or both (mixed into one track)
    /// into a finished video, in place. Blocks on FFmpeg.
    static func muxAudio(video: URL, audio: Track?, mic: Track?) throws {
        func path(_ track: Track?, _ body: (UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>?)
            -> UnsafeMutablePointer<CChar>? {
            guard let track else { return body(nil) }
            return track.url.path.withCString { body($0) }
        }
        _ = try check(take(video.path.withCString { videoPath in
            path(audio) { audioPath in
                path(mic) { micPath in
                    rc_mux_audio(videoPath, audioPath, audio?.seconds ?? 0, micPath, mic?.seconds ?? 0)
                }
            }
        }))
    }

    /// The microphones FFmpeg's AVFoundation input lists, by name.
    static func microphones() throws -> [String] {
        try check(take(rc_microphones()))["microphones"] as? [String] ?? []
    }

    /// `from..to` seconds of a video or GIF into `<stem>-trimmed.<ext>`
    /// beside it, through the core trim. Blocks on FFmpeg.
    static func saveTrimmed(_ source: URL, from: Double, to: Double) throws -> URL {
        let answer = try check(take(source.path.withCString { rc_save_trimmed($0, from, to) }))
        return URL(fileURLWithPath: answer["path"] as? String ?? "")
    }

    static func copyFile(_ url: URL) throws {
        _ = try check(take(url.path.withCString { rc_copy_file($0) }))
    }

    /// Draw the editor's marks over `source` through the core, the way the
    /// Windows editor saves, and write the PNG. `out` nil writes the core's
    /// `<stem>-edited.png` beside the source. Blocks; returns the file.
    static func render(_ source: URL, document: EditorDocument, to out: URL?) throws -> URL {
        let marks = try document.annotationsJSON()
        let beautify = try document.beautifyJSON()
        let answer = try check(take(source.path.withCString { sourcePath in
            marks.withCString { marksText in
                beautify.withCString { beautifyText in
                    if let out {
                        out.path.withCString { rc_render_file(sourcePath, marksText, beautifyText, $0) }
                    } else {
                        rc_render_file(sourcePath, marksText, beautifyText, nil)
                    }
                }
            }
        }))
        return URL(fileURLWithPath: answer["path"] as? String ?? "")
    }

    /// Where Save writes for `url`: the core's `<stem>-edited.png` beside it.
    static func editedPath(_ url: URL) throws -> URL {
        let answer = try check(take(url.path.withCString { rc_edited_path($0) }))
        return URL(fileURLWithPath: answer["path"] as? String ?? "")
    }

    /// Characters of `text` the render font cannot draw; empty when none.
    static func missingGlyphs(_ text: String) -> String {
        take(text.withCString { rc_missing_glyphs($0) })["missing"] as? String ?? ""
    }

    /// The same render into a new temporary PNG, for Copy.
    static func renderPreview(_ source: URL, document: EditorDocument) throws -> URL {
        let marks = try document.annotationsJSON()
        let beautify = try document.beautifyJSON()
        let answer = try check(take(source.path.withCString { sourcePath in
            marks.withCString { marksText in
                beautify.withCString { rc_render_preview(sourcePath, marksText, $0) }
            }
        }))
        return URL(fileURLWithPath: answer["path"] as? String ?? "")
    }

    /// Where a recording made outside FFmpeg is written, then filed: the
    /// same temp directory and file name the core gives its own recordings.
    static func recordingPaths(gif: Bool) throws -> (temp: URL, final: URL) {
        let answer = try check(take(rc_recording_paths(gif)))
        return (URL(fileURLWithPath: answer["temp"] as? String ?? ""),
                URL(fileURLWithPath: answer["final"] as? String ?? ""))
    }

    /// The GIF made from a finished capture file. Blocks on FFmpeg.
    static func encodeGif(_ source: URL, to gif: URL) throws {
        _ = try check(take(source.path.withCString { sourcePath in
            gif.path.withCString { rc_encode_gif(sourcePath, $0) }
        }))
    }
}

/// A recording in progress, whichever engine writes it. Every call blocks, so
/// callers run them off the main thread.
protocol Recorder: AnyObject, Sendable {
    func pause() throws
    func resume() throws
    func stop() throws -> Core.Saved
    func cancel()
}

/// One FFmpeg recording. Every call blocks on FFmpeg, so callers run them off
/// the main thread.
final class RecordingHandle: Recorder, @unchecked Sendable {
    private var raw: OpaquePointer?
    /// One call at a time. Pause, stop and cancel run on different detached
    /// tasks; without this a stop could free the Rust handle while a pause
    /// was still using it.
    private let lock = NSLock()

    init(gif: Bool, rect: PixelRect) throws {
        var error: UnsafeMutablePointer<CChar>?
        raw = rc_record_start(gif ? 1 : 0, rect.x, rect.y, rect.width, rect.height, &error)
        if raw == nil {
            var message = String(localized: "recording did not start")
            if let error {
                message = (try? JSONSerialization.jsonObject(with: Data(String(cString: error).utf8))
                    as? [String: Any])?["error"] as? String ?? message
                rc_free(error)
            }
            throw CoreError(message: message)
        }
    }

    private func call(_ body: (OpaquePointer?) -> UnsafeMutablePointer<CChar>?) throws -> [String: Any] {
        guard raw != nil else { throw CoreError(message: String(localized: "the recording has already ended")) }
        guard let pointer = body(raw) else {
            throw CoreError(message: String(localized: "the capture core returned nothing"))
        }
        defer { rc_free(pointer) }
        let answer = (try? JSONSerialization.jsonObject(with: Data(String(cString: pointer).utf8)))
            as? [String: Any] ?? [:]
        if let message = answer["error"] as? String { throw CoreError(message: message) }
        return answer
    }

    func pause() throws { try lock.withLock { _ = try call { rc_record_pause($0) } } }
    func resume() throws { try lock.withLock { _ = try call { rc_record_resume($0) } } }

    func stop() throws -> Core.Saved {
        lock.lock()
        defer {
            raw = nil
            lock.unlock()
        }
        let answer = try call { rc_record_stop($0) }
        return Core.Saved(
            path: URL(fileURLWithPath: answer["path"] as? String ?? ""),
            note: (answer["clipboard_error"] as? String).map { String(localized: "not copied: \($0)") }
        )
    }

    func cancel() {
        lock.withLock {
            rc_record_cancel(raw)
            raw = nil
        }
    }
}
