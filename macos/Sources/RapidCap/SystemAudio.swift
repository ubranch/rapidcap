// Sound for a video recording: system audio, the microphone, or both.
//
// FFmpeg's macOS input sees screens and microphones, never what the Mac
// plays, so the sound comes from ScreenCaptureKit instead: one audio-only
// stream that carries system audio and, when one is chosen, the microphone.
// Each is written to its own AAC file beside the video, and the core
// (`rc_mux_audio`) puts them into the video - mixed into one track when there
// are two - once everything has stopped. Pauses are cut out of the sound the
// same way the core cuts them out of the video.

import AVFoundation
import ScreenCaptureKit

/// One AAC file written from sample buffers in real time. Touched only on
/// the owning recorder's queue.
private final class SoundTrack {
    let url: URL
    private let writer: AVAssetWriter
    private let input: AVAssetWriterInput
    private var first: CMTime?
    private var lastEnd: CMTime?
    private var shift = CMTime.zero
    private var written = CMTime.zero
    /// Set on resume: the next buffer measures the pause and shifts past it.
    var resumed = false

    init(name: String, bitrate: Int, channels: Int) throws {
        url = FileManager.default.temporaryDirectory
            .appendingPathComponent("rapidcap-\(name)-\(UUID().uuidString).m4a")
        writer = try AVAssetWriter(outputURL: url, fileType: .m4a)
        input = AVAssetWriterInput(mediaType: .audio, outputSettings: [
            AVFormatIDKey: kAudioFormatMPEG4AAC,
            AVSampleRateKey: 48_000,
            AVNumberOfChannelsKey: channels,
            AVEncoderBitRateKey: bitrate,
        ])
        input.expectsMediaDataInRealTime = true
        writer.add(input)
    }

    var started: Bool { first != nil }

    func append(_ buffer: CMSampleBuffer) {
        let start = buffer.presentationTimeStamp
        let length = buffer.duration.isValid
            ? buffer.duration
            : CMTime(value: CMTimeValue(buffer.numSamples), timescale: 48_000)
        if first == nil {
            guard writer.startWriting() else { return }
            writer.startSession(atSourceTime: start)
            first = start
        }
        // The time spent paused, taken out so the track runs on without a gap.
        if resumed, let lastEnd {
            shift = shift + (start - lastEnd)
            resumed = false
        }
        lastEnd = start + length

        var sample = buffer
        if shift != .zero {
            var timing = CMSampleTimingInfo(duration: length, presentationTimeStamp: start - shift,
                                            decodeTimeStamp: .invalid)
            var copy: CMSampleBuffer?
            CMSampleBufferCreateCopyWithNewTiming(allocator: nil, sampleBuffer: buffer, sampleTimingEntryCount: 1,
                                                  sampleTimingArray: &timing, sampleBufferOut: &copy)
            guard let copy else { return }
            sample = copy
        }
        if input.isReadyForMoreMediaData, input.append(sample), let first {
            written = start - shift + length - first
        }
    }

    /// Mark the end; the seconds written, or nil when nothing arrived.
    func markFinished() -> Double? {
        guard first != nil else { return nil }
        input.markAsFinished()
        return written.seconds
    }

    func close(seconds: Double?, silent: String) async -> Result<Core.Track, Error> {
        guard let seconds else {
            discard()
            return .failure(CoreError(message: silent))
        }
        await writer.finishWriting()
        guard writer.status == .completed else {
            discard()
            return .failure(writer.error ?? CoreError(message: String(localized: "the sound track could not be written")))
        }
        return .success(Core.Track(url: url, seconds: seconds))
    }

    func cancel() {
        if first != nil { writer.cancelWriting() }
        discard()
    }

    func discard() {
        try? FileManager.default.removeItem(at: url)
    }
}

final class SystemAudio: NSObject, SCStreamOutput, @unchecked Sendable {
    private let queue = DispatchQueue(label: "com.inspire.rapidcap.system-audio")
    private let system: SoundTrack?
    private let mic: SoundTrack?
    private var stream: SCStream?
    /// Set when part of the sound asked for could not start.
    private(set) var warning: String?

    // Touched only on `queue`.
    private var paused = false
    /// Set by `end()` and `cancel()`: no buffer after it is written, so the
    /// tracks stop when the video does and a late callback cannot start a
    /// new file after a cancel.
    private var ended = false

    private init(system: SoundTrack?, mic: SoundTrack?) {
        self.system = system
        self.mic = mic
    }

    /// The AVFoundation device with this name (what `rc_microphones` lists),
    /// as the unique ID ScreenCaptureKit takes.
    static func microphoneID(named name: String) -> String? {
        AVCaptureDevice.DiscoverySession(deviceTypes: [.microphone, .external], mediaType: .audio,
                                         position: .unspecified)
            .devices.first { $0.localizedName == name }?.uniqueID
    }

    /// `systemAudio` records what the Mac plays; `microphone` names a device
    /// from `rc_microphones`, nil for none. A missing microphone is skipped
    /// with a `warning`; it throws only when nothing is left to record.
    static func start(bitrate: Int, channels: Int, systemAudio: Bool, microphone: String?) async throws -> SystemAudio {
        // A chosen microphone that is not plugged in costs only itself:
        // system audio still records, and `warning` says what is missing.
        let micID = microphone.flatMap(microphoneID(named:))
        let warning = microphone.flatMap { micID == nil ? String(localized: "microphone not found: \($0)") : nil }
        guard systemAudio || micID != nil else {
            throw CoreError(message: warning ?? String(localized: "no sound was asked for"))
        }
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        guard let display = content.displays.first else {
            throw CoreError(message: String(localized: "no display to take system audio from"))
        }
        let config = SCStreamConfiguration()
        config.capturesAudio = systemAudio
        config.excludesCurrentProcessAudio = true
        config.sampleRate = 48_000
        config.channelCount = channels
        if let micID {
            config.captureMicrophone = true
            config.microphoneCaptureDeviceID = micID
        }
        // The stream always carries video too; keep that half as small and
        // as rare as it goes, since nothing reads it.
        config.width = 2
        config.height = 2
        config.minimumFrameInterval = CMTime(value: 1, timescale: 1)

        let recorder = SystemAudio(
            system: systemAudio ? try SoundTrack(name: "audio", bitrate: bitrate, channels: channels) : nil,
            mic: micID != nil ? try SoundTrack(name: "mic", bitrate: bitrate, channels: channels) : nil)
        recorder.warning = warning
        let stream = SCStream(filter: SCContentFilter(display: display, excludingWindows: []),
                              configuration: config, delegate: nil)
        if systemAudio {
            try stream.addStreamOutput(recorder, type: .audio, sampleHandlerQueue: recorder.queue)
        }
        if micID != nil {
            try stream.addStreamOutput(recorder, type: .microphone, sampleHandlerQueue: recorder.queue)
        }
        try await stream.startCapture()
        recorder.stream = stream
        return recorder
    }

    func pause() { queue.sync { paused = true } }

    func resume() {
        queue.sync {
            paused = false
            system?.resumed = true
            mic?.resumed = true
        }
    }

    /// Take no more sound. Called the moment Stop is pressed, alongside
    /// the picture's own stop, so the tracks end together.
    func end() { queue.sync { ended = true } }

    /// Close the files: each track asked for, written or failed.
    func finish() async -> (audio: Result<Core.Track, Error>?, mic: Result<Core.Track, Error>?) {
        end()
        try? await stream?.stopCapture()
        let (systemSeconds, micSeconds) = queue.sync { (system?.markFinished(), mic?.markFinished()) }
        let audio = await system?.close(seconds: systemSeconds,
                                        silent: String(localized: "no sound arrived from the system"))
        let voice = await mic?.close(seconds: micSeconds,
                                     silent: String(localized: "no sound arrived from the microphone"))
        return (audio, voice)
    }

    func cancel() {
        let stream = stream
        Task { try? await stream?.stopCapture() }
        queue.sync {
            ended = true
            system?.cancel()
            mic?.cancel()
        }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer buffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard buffer.isValid, !paused, !ended else { return }
        switch type {
        case .audio: system?.append(buffer)
        case .microphone: mic?.append(buffer)
        default: break
        }
    }
}
