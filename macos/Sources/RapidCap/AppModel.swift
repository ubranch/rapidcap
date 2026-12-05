// The capture state machine and everything the views read.
//
// The same states as `rapidcap_capture::CaptureState`, owned here rather than
// in Rust: on macOS the core is a library of blocking calls, and sequencing
// them - overlay, countdown, record, finalize - is UI work.

import AppKit
import Observation
import SwiftUI

enum CaptureKind: String {
    case region, window, video, gif, fullscreen, repeatRegion
    /// Copy text: OCR (or a QR / barcode payload) of a region to the clipboard.
    case text
    /// Pin: a region shown in a floating window above everything.
    case pin

    var noun: String {
        switch self {
        case .region, .repeatRegion: String(localized: "Region")
        case .fullscreen: String(localized: "Screen")
        case .window: String(localized: "Window")
        case .video: String(localized: "Video")
        case .gif: String(localized: "GIF")
        case .text: String(localized: "Text")
        case .pin: String(localized: "Pin")
        }
    }

    var isRecording: Bool { self == .video || self == .gif }
}

enum CaptureState: Equatable {
    case idle
    case selecting(CaptureKind)
    case countdown(CaptureKind, Int)
    case recording(CaptureKind)
    case paused(CaptureKind)
    case finalizing(CaptureKind)

    var kind: CaptureKind? {
        switch self {
        case .idle: nil
        case let .selecting(kind), let .countdown(kind, _), let .recording(kind),
             let .paused(kind), let .finalizing(kind): kind
        }
    }

    var isBusy: Bool { self != .idle }
}

enum Screen: Hashable {
    case panel, settings, gallery
}

/// Each window has one fixed size; nothing resizes to its content.
enum PanelSize {
    static func of(_ screen: Screen) -> CGSize {
        switch screen {
        case .panel: CGSize(width: 372, height: 256)
        case .settings: CGSize(width: 440, height: 540)
        case .gallery: CGSize(width: 540, height: 460)
        }
    }
}

@MainActor
@Observable
final class AppModel {
    var settings: Settings
    let paths: Paths
    let version: String
    var state: CaptureState = .idle {
        // Out of screenshots and recordings only while a capture runs, so
        // ordinary screenshot tools can still photograph the panel.
        didSet {
            panel?.sharingType = state.isBusy ? .none : .readOnly
            if state != oldValue { onStateChange?(state) }
        }
    }
    /// Shows a window; set by the app delegate, which owns them.
    @ObservationIgnored var onOpen: ((Screen) -> Void)?
    /// Lets the menu bar icon follow the capture state.
    @ObservationIgnored var onStateChange: ((CaptureState) -> Void)?
    var error: String?
    var lastSaved: URL?
    var recordingStarted: Date?
    var pausedTotal: TimeInterval = 0
    private var pausedAt: Date?
    /// Bumped whenever the capture folder may have changed - a capture landed,
    /// or Recent captures was opened - so the gallery lists it again.
    var capturesVersion = 0

    @ObservationIgnored private var recording: (any Recorder)?
    @ObservationIgnored private var countdownTask: Task<Void, Never>?
    @ObservationIgnored private var countdownPick: Pick?
    @ObservationIgnored private var savedClearTask: Task<Void, Never>?
    @ObservationIgnored private var hidPanel = false
    /// Bumped by every recording start and every cancel. A start that comes
    /// back from FFmpeg checks it, so a slow start from a cancelled session
    /// is never mistaken for the countdown of a newer one.
    @ObservationIgnored private var session = 0
    @ObservationIgnored private var audio: SystemAudio?
    /// Background work Quit has to wait for: an FFmpeg start or a save.
    @ObservationIgnored private var unsettled = 0
    @ObservationIgnored private var toggling = false
    @ObservationIgnored private var onSettled: (() -> Void)?
    @ObservationIgnored let overlay = OverlayController()
    @ObservationIgnored let hud = HudController()
    @ObservationIgnored let frame = FrameController()
    @ObservationIgnored let clicks = ClickHighlighter()
    @ObservationIgnored let measurer = MeasureController()
    @ObservationIgnored let toast = ToastController()
    @ObservationIgnored let pins = PinController()
    @ObservationIgnored weak var panel: NSWindow?

    /// False when settings.json did not load: the model then runs on
    /// stand-ins, and saving them would overwrite the user's real file.
    @ObservationIgnored private var settingsLoaded = false

    init() {
        do {
            (settings, paths, version) = try Core.load()
            settingsLoaded = true
        } catch {
            settings = Settings.fallback
            let home = FileManager.default.homeDirectoryForCurrentUser.path
            paths = Paths(
                capture_root: home + "/Documents/RapidCap/Screenshots",
                settings_file: home + "/Library/Application Support/RapidCap/settings.json",
                temp_dir: home + "/Library/Caches/RapidCap/Temp",
                thumb_dir: home + "/Library/Caches/RapidCap/Thumbnails"
            )
            version = "?"
            self.error = String(localized: "Settings could not be read: \(error.localizedDescription)")
        }
    }

    // MARK: windows

    /// Settings and Recent captures are windows of their own, beside the
    /// panel. One window with screens inside it lost clicks on its Back
    /// button, so there is no Back button any more.
    func open(_ screen: Screen) { onOpen?(screen) }

    /// The capture shown in RapidCap's own preview window, or nil while that
    /// window is hidden. Nil is what tears the preview's view down, so a
    /// video player inside it stops and lets go of the file.
    var previewing: URL?
    /// Shows the preview window; set by the app delegate, which owns it.
    @ObservationIgnored var onPreview: ((URL) -> Void)?
    /// Hides the preview window; set by the app delegate.
    @ObservationIgnored var onClosePreview: (() -> Void)?

    /// Opens a capture in RapidCap's preview window rather than handing it
    /// to Preview.app or QuickTime. Another capture replaces the shown one.
    func preview(_ url: URL) {
        previewing = url
        onPreview?(url)
    }

    /// Moves a capture to the Trash and forgets it everywhere it is shown:
    /// the panel's "Saved" chip, an open preview and the gallery.
    @discardableResult
    func trash(_ url: URL) -> Bool {
        guard (try? FileManager.default.trashItem(at: url, resultingItemURL: nil)) != nil else { return false }
        // The gallery lists the folder and the core reports a path, so the
        // two URLs can differ in form; compare the resolved file paths.
        let same = { (other: URL?) in other?.resolvingSymlinksInPath().path == url.resolvingSymlinksInPath().path }
        if same(lastSaved) {
            savedClearTask?.cancel()
            lastSaved = nil
        }
        if same(previewing) { closePreview() }
        capturesVersion += 1
        return true
    }

    func closePreview() {
        previewing = nil
        onClosePreview?()
    }

    /// The still open in the editor window, or nil while it is hidden.
    var editing: URL?
    /// Shows the editor window; set by the app delegate.
    @ObservationIgnored var onEdit: ((URL) -> Void)?
    /// Hides the editor window; set by the app delegate.
    @ObservationIgnored var onCloseEditor: (() -> Void)?

    /// Opens a still in the annotation editor. Another still replaces the
    /// open one, and its unsaved marks with it.
    func edit(_ url: URL) {
        guard isStill(url) else { return }
        dropEditingSource()
        // A private copy of the pixels as opened: Save may write over `url`
        // itself (an `-edited` file), and a later export must not draw the
        // marks on top of marks already saved.
        let copy = FileManager.default.temporaryDirectory
            .appendingPathComponent("rapidcap-edit-\(UUID().uuidString).\(url.pathExtension)")
        editingSource = (try? FileManager.default.copyItem(at: url, to: copy)) != nil ? copy : nil
        guard editingSource != nil else { return }
        editing = url
        onEdit?(url)
    }

    func closeEditor() {
        editing = nil
        dropEditingSource()
        onCloseEditor?()
    }

    /// The editor's private copy of the open still.
    var editingSource: URL?

    func dropEditingSource() {
        if let editingSource { try? FileManager.default.removeItem(at: editingSource) }
        editingSource = nil
    }

    // MARK: settings

    func update(_ change: (inout Settings) -> Void) {
        var next = settings
        change(&next)
        guard next != settings else { return }
        settings = next
        guard settingsLoaded else { return }
        do {
            try Core.save(next)
        } catch {
            self.error = String(localized: "Settings were not saved: \(error.localizedDescription)")
        }
    }

    // MARK: commands

    func trigger(_ kind: CaptureKind) {
        // The ruler is not a capture state; a capture begun over it closes it,
        // or its windows would sit over the pick and the recording.
        if measurer.isOpen { measurer.close() }
        switch state {
        case .idle:
            begin(kind)
        case let .selecting(current):
            overlay.close()
            state = .idle
            if current != kind { begin(kind) } else { restorePanel() }
        case let .recording(current), let .paused(current):
            if current == kind { stop() }
        case let .countdown(current, _):
            if current == kind { cancel() }
        case .finalizing:
            break
        }
    }

    /// The pixel ruler over a still of every display; a second press closes it.
    func measure() {
        if measurer.isOpen { return measurer.close() }
        guard state == .idle else { return }
        measurer.open { [weak self] problem in
            if let problem { self?.error = problem }
        }
    }

    func togglePause() {
        // One pause or resume at a time: a second press while FFmpeg is still
        // closing or opening a segment would ask it to do the same twice.
        guard let recording, !toggling else { return }
        let mine = session
        switch state {
        case let .recording(kind):
            toggling = true
            perform { try recording.pause() } then: { [weak self] ok in
                guard let self else { return }
                toggling = false
                // Failed, or stopped, cancelled or replaced while FFmpeg paused.
                guard ok, mine == session, state == .recording(kind) else { return }
                audio?.pause()
                clicks.pause()
                pausedAt = Date()
                state = .paused(kind)
            }
        case let .paused(kind):
            toggling = true
            perform { try recording.resume() } then: { [weak self] ok in
                guard let self else { return }
                toggling = false
                guard ok, mine == session, state == .paused(kind) else { return }
                audio?.resume()
                clicks.resume()
                if let pausedAt { pausedTotal += Date().timeIntervalSince(pausedAt) }
                pausedAt = nil
                state = .recording(kind)
            }
        default:
            break
        }
    }

    func cancel() {
        session += 1
        audio?.cancel()
        audio = nil
        switch state {
        case .selecting:
            overlay.close()
            state = .idle
            restorePanel()
        case .countdown:
            countdownTask?.cancel()
            Hotkeys.shared.holdCountdownKeys(nil)
            countdownPick = nil
            hud.close()
            frame.close()
            clicks.close()
            state = .idle
            restorePanel()
        case .recording, .paused:
            let handle = recording
            recording = nil
            Task.detached { handle?.cancel() }
            hud.close()
            frame.close()
            clicks.close()
            state = .idle
            restorePanel()
        default:
            break
        }
    }

    /// For Quit. Stops a recording on the spot, and answers whether the app
    /// can go now; if not, `then` runs once a start or a save in flight has
    /// finished, so neither leaves FFmpeg or a half-written file behind.
    func prepareToQuit(then: @escaping () -> Void) -> Bool {
        if let handle = recording {
            recording = nil
            handle.cancel()
        }
        cancel()
        guard unsettled > 0 else { return true }
        onSettled = then
        return false
    }

    /// Work Quit waits for, such as an editor export still writing.
    func beginWork() { unsettled += 1 }
    func endWork() { settle() }

    private func settle() {
        unsettled -= 1
        if unsettled == 0, let onSettled {
            self.onSettled = nil
            onSettled()
        }
    }

    /// `--e2e` only: the recording flow from the countdown on, for a region
    /// given here instead of picked in the overlay.
    func record(_ kind: CaptureKind, at points: CGRect) {
        error = nil
        state = .selecting(kind)
        startCountdown(kind, Pick(points: points, processName: nil))
    }

    func elapsed(at now: Date) -> TimeInterval {
        guard let recordingStarted else { return 0 }
        let paused = pausedTotal + (pausedAt.map { now.timeIntervalSince($0) } ?? 0)
        return max(0, now.timeIntervalSince(recordingStarted) - paused)
    }

    // MARK: flow

    private func begin(_ kind: CaptureKind) {
        error = nil
        guard CGPreflightScreenCaptureAccess() else {
            CGRequestScreenCaptureAccess()
            error = String(localized: "Allow RapidCap in System Settings › Privacy & Security › Screen Recording.")
            return
        }
        // No overlay for these: the shot is known before anything is shown.
        // No overlay for these: the shot is known before anything is shown.
        if kind == .fullscreen || kind == .repeatRegion {
            state = .finalizing(kind)
            Task { [weak self] in
                guard let self else { return }
                let pick = kind == .fullscreen ? await self.screenUnderCursor() : await self.repeatPick()
                guard case .finalizing(kind) = self.state else { return }
                self.state = .idle
                // No last region, or it no longer fits its display.
                guard var pick else { return self.begin(.region) }
                if self.stillDelay(kind) > 0 {
                    // The shot is taken live when the countdown ends, not
                    // from the still that found the pick.
                    Core.releaseFrozen()
                    pick.image = nil
                    // Exact pixels belong to the still's display scale; the
                    // live shot reads `pixels` from the points instead.
                    pick.exact = nil
                    self.startCountdown(kind, pick)
                } else {
                    self.act(kind, pick)
                }
            }
            return
        }
        state = .selecting(kind)
        if settings.hide_panel_while_capturing, let panel, panel.isVisible {
            panel.orderOut(nil)
            hidPanel = true
        }
        // A delayed still is taken live after the countdown, so nothing is
        // held for it either.
        let delayed = stillDelay(kind) > 0
        overlay.open(pickWindow: kind == .window, holdsStill: !kind.isRecording && !delayed,
                     cutOnly: kind == .text || kind == .pin) { [weak self] pick in
            guard let self else { return }
            guard let pick else {
                self.state = .idle
                self.restorePanel()
                return
            }
            if kind.isRecording || delayed {
                self.startCountdown(kind, pick)
            } else {
                self.act(kind, pick)
            }
        }
    }

    /// The whole display under the pointer, cut from a still of it.
    private func screenUnderCursor() async -> Pick? {
        let mouse = NSEvent.mouseLocation
        guard let screen = NSScreen.screens.first(where: { $0.frame.contains(mouse) }) ?? NSScreen.main,
              let id = screen.displayID, let still = await FrozenDisplay.grab([screen])[id]
        else { return nil }
        Core.releaseFrozen()
        let whole = PixelRect(x: 0, y: 0, width: UInt32(still.width), height: UInt32(still.height))
        var pick = still.hold(whole, processName: nil)
        pick.local = nil // a full screen is not a region to repeat
        return pick
    }

    /// The last region, in the same pixels of the same display. Nil when
    /// that display is gone or the region no longer fits wholly on it.
    private func repeatPick() async -> Pick? {
        guard let last = settings.last_region, let id = UInt32(last.display), last.x >= 0, last.y >= 0,
              let screen = NSScreen.screens.first(where: { $0.displayID == id }),
              let still = await FrozenDisplay.grab([screen])[id],
              Int(last.x) + Int(last.width) <= still.width, Int(last.y) + Int(last.height) <= still.height
        else { return nil }
        Core.releaseFrozen()
        return still.hold(PixelRect(x: last.x, y: last.y, width: last.width, height: last.height),
                          processName: nil)
    }

    /// Only `last_region` is written, through the core, which leaves every
    /// other setting on disk alone - and writes nothing when the file did
    /// not load, since this model then runs on stand-in settings.
    private func remember(_ pick: Pick) {
        guard settingsLoaded, let id = pick.display, let local = pick.local else { return }
        let region = LastRegion(display: String(id), x: local.x, y: local.y, width: local.width, height: local.height)
        guard settings.last_region != region else { return }
        settings.last_region = region
        Task { [weak self] in
            let saved = await offMain { Result { try Core.setLastRegion(region) } }
            if case let .failure(problem) = saved {
                self?.error = String(localized: "Last region not saved: \(problem.localizedDescription)")
            }
        }
    }

    private func shoot(_ kind: CaptureKind, _ pick: Pick) {
        if kind == .region || kind == .repeatRegion { remember(pick) }
        state = .finalizing(kind)
        Task { [weak self] in
            // The overlay has to be gone from the window server before the
            // frame is read, or its dim lands in the screenshot.
            try? await Task.sleep(for: .milliseconds(120))
            let result = await offMain { Result { try Core.screenshot(pick.pixels, processName: pick.processName) } }
            self?.finish(result)
        }
    }

    /// Enter or a click on the HUD during the countdown: record or shoot now.
    func startNow() {
        guard case let .countdown(kind, remaining) = state, remaining > 0, let pick = countdownPick else { return }
        countdownTask?.cancel()
        countdownDone(kind, pick)
    }

    /// The screenshot delay for a still; recordings have their own countdown.
    private func stillDelay(_ kind: CaptureKind) -> Int {
        kind.isRecording ? 0 : max(0, settings.screenshot.countdown_seconds)
    }

    private func countdownDone(_ kind: CaptureKind, _ pick: Pick) {
        if kind.isRecording { return startRecording(kind, pick) }
        Hotkeys.shared.holdCountdownKeys(nil)
        countdownPick = nil
        hud.close()
        frame.close()
        clicks.close()
        guard kind != .text, kind != .pin else {
            state = .idle
            return act(kind, pick)
        }
        // A fresh still of the display, the same as the overlay takes: it
        // leaves RapidCap's own windows (preview, settings) out, where the
        // core's live capture would photograph them.
        state = .finalizing(kind)
        Task { [weak self] in
            let centre = CGPoint(x: pick.points.midX, y: pick.points.midY)
            var held = pick
            if let screen = NSScreen.screens.first(where: { $0.frame.contains(centre) }),
               let id = screen.displayID,
               let still = await FrozenDisplay.grab([screen])[id],
               let local = still.localPixels(pick.points) {
                held = still.hold(local, processName: pick.processName)
            }
            guard let self, case .finalizing(kind) = self.state else { return Core.releaseFrozen() }
            self.state = .idle
            self.shoot(kind, held)
        }
    }

    /// What a picked still turns into.
    private func act(_ kind: CaptureKind, _ pick: Pick) {
        switch kind {
        case .text: extractText(pick)
        case .pin: pinPick(pick)
        default: shoot(kind, pick)
        }
    }

    private func startCountdown(_ kind: CaptureKind, _ pick: Pick) {
        frame.show(around: pick.points, model: self)
        hud.show(model: self, near: pick.points)
        let seconds = kind.isRecording ? settings.countdown_seconds : stillDelay(kind)
        countdownPick = pick
        if seconds > 0 {
            // In countdown before the keys are taken, so a cancel that comes
            // first finds the countdown and ends it, keys included.
            state = .countdown(kind, seconds)
            Hotkeys.shared.holdCountdownKeys { [weak self] key in
                switch key {
                case .start: self?.startNow()
                case .cancel: if case .countdown = self?.state { self?.cancel() }
                }
            }
        }
        countdownTask = Task { [weak self] in
            for remaining in stride(from: seconds, to: 0, by: -1) {
                self?.state = .countdown(kind, remaining)
                try? await Task.sleep(for: .seconds(1))
                if Task.isCancelled { return }
            }
            self?.countdownDone(kind, pick)
        }
    }

    private func startRecording(_ kind: CaptureKind, _ pick: Pick) {
        Hotkeys.shared.holdCountdownKeys(nil)
        countdownPick = nil
        state = .countdown(kind, 0)
        session += 1
        let mine = session
        unsettled += 1
        if kind == .video && (settings.audio.enabled || settings.audio.microphone != nil) { attachAudio(mine) }
        let rect = pick.pixels
        let area = ScreenRecorder.area(pick.points)
        let gif = kind == .gif
        let fps = gif ? settings.gif.fps : settings.video.fps
        let bitrate = gif ? 0 : settings.video.bitrate
        if settings.show_clicks { clicks.show(over: pick.points) }
        let shown = clicks.windowID
        Task { [weak self] in
            var sck: (any Recorder)?
            var fallback: String?
            // ScreenCaptureKit first; FFmpeg when that does not start, so a
            // recording is never lost to it.
            if let area {
                do {
                    sck = try await ScreenRecorder.start(area, fps: fps, bitrate: bitrate, gif: gif,
                                                         shown: shown)
                } catch {
                    fallback = error.localizedDescription
                }
            }
            let result: Result<any Recorder, Error>
            if let sck {
                result = .success(sck)
            } else {
                result = await offMain { Result<any Recorder, Error> { try RecordingHandle(gif: kind == .gif, rect: rect) } }
            }
            guard let self else { return }
            defer { self.settle() }
            // Cancelled while FFmpeg was starting, and maybe a new capture
            // begun since: this result belongs to nobody now.
            guard mine == self.session, case .countdown = self.state else {
                if case let .success(handle) = result { await offMain { handle.cancel() } }
                return
            }
            switch result {
            case let .success(handle):
                self.recording = handle
                self.recordingStarted = Date()
                self.pausedTotal = 0
                self.pausedAt = nil
                self.state = .recording(kind)
                if let fallback {
                    self.error = String(localized: "Recording with FFmpeg: ScreenCaptureKit did not start: \(fallback)")
                }
            case let .failure(error):
                self.audio?.cancel()
                self.audio = nil
                self.hud.close()
                self.frame.close()
                self.clicks.close()
                self.state = .idle
                self.error = error.localizedDescription
                self.restorePanel()
            }
        }
    }

    /// System audio and the microphone, started beside the picture but never
    /// waited for: if the system is slow to hand over sound - a permission
    /// prompt, say - the recording goes ahead and the tracks join when they
    /// come. The core lines them up by their ends, so a late start only means
    /// silence first.
    private func attachAudio(_ mine: Int) {
        let settings = settings.audio
        Task { [weak self] in
            let result: Result<SystemAudio, Error>
            do {
                result = .success(try await SystemAudio.start(bitrate: settings.bitrate, channels: settings.channels,
                                                              systemAudio: settings.enabled,
                                                              microphone: settings.microphone))
            } catch {
                result = .failure(error)
            }
            guard let self else { return }
            let live: Bool = switch self.state {
            case .countdown, .recording, .paused: mine == self.session
            default: false
            }
            switch result {
            case let .success(recorder) where live:
                if case .paused = self.state { recorder.pause() }
                self.audio = recorder
                if let warning = recorder.warning {
                    self.error = warning
                }
            case let .success(recorder):
                recorder.cancel()
            case let .failure(problem) where live:
                self.error = String(localized: "Recording without sound: \(problem.localizedDescription)")
            case .failure:
                break
            }
        }
    }

    private func stop() {
        guard let handle = recording, let kind = state.kind else { return }
        recording = nil
        let sound = audio
        audio = nil
        state = .finalizing(kind)
        frame.close()
        clicks.close()
        unsettled += 1
        // Sound and picture stop at the same moment; closing the files can
        // then take as long as each needs.
        sound?.end()
        Task { [weak self] in
            async let tracks = sound?.finish()
            var result = await offMain { Result { try handle.stop() } }
            let finished = await tracks
            let audio = try? finished?.audio?.get()
            let mic = try? finished?.mic?.get()
            let failures = [finished?.audio, finished?.mic].compactMap { track -> String? in
                if case let .failure(problem)? = track { return problem.localizedDescription }
                return nil
            }
            switch result {
            case let .success(saved) where audio != nil || mic != nil:
                let mixed = await offMain { Result { try Core.muxAudio(video: saved.path, audio: audio, mic: mic) } }
                if case let .failure(problem) = mixed {
                    for track in [audio, mic].compactMap({ $0 }) { try? FileManager.default.removeItem(at: track.url) }
                    result = .success(Core.Saved(path: saved.path,
                                                 note: String(localized: "saved without sound: \(problem.localizedDescription)")))
                } else if let missing = failures.first {
                    result = .success(Core.Saved(path: saved.path,
                                                 note: String(localized: "saved without part of the sound: \(missing)")))
                }
            case let .success(saved):
                if let missing = failures.first {
                    result = .success(Core.Saved(path: saved.path,
                                                 note: String(localized: "saved without sound: \(missing)")))
                }
            case .failure:
                for track in [audio, mic].compactMap({ $0 }) { try? FileManager.default.removeItem(at: track.url) }
            }
            self?.finish(result)
            self?.settle()
        }
    }

    private func finish(_ result: Result<Core.Saved, Error>) {
        hud.close()
        frame.close()
        clicks.close()
        state = .idle
        recordingStarted = nil
        switch result {
        case let .success(saved):
            lastSaved = saved.path
            capturesVersion += 1
            if let note = saved.note { error = String(localized: "Saved, but \(note)") }
            savedClearTask?.cancel()
            savedClearTask = Task { [weak self] in
                try? await Task.sleep(for: .seconds(8))
                if !Task.isCancelled { self?.lastSaved = nil }
            }
        case let .failure(failure):
            error = failure.localizedDescription
        }
        restorePanel()
    }

    /// Blocking core work off the main thread; `done` runs either way, told
    /// whether it worked, so whoever waits on it is always released.
    private func perform(_ work: @escaping @Sendable () throws -> Void, then done: @escaping (Bool) -> Void) {
        Task { [weak self] in
            let result = await offMain { Result { try work() } }
            if case let .failure(error) = result { self?.error = error.localizedDescription }
            if case .success = result { done(true) } else { done(false) }
        }
    }

    /// Bring back the panel only if the capture hid it. A capture started from
    /// a hotkey or the menu bar with the panel closed leaves it closed.
    func restorePanel() {
        guard hidPanel else { return }
        hidPanel = false
        panel?.orderFront(nil)
    }

    // MARK: folders

    var captureRoot: URL { URL(fileURLWithPath: paths.capture_root) }

    func openOutput() {
        try? FileManager.default.createDirectory(at: captureRoot, withIntermediateDirectories: true)
        NSWorkspace.shared.open(captureRoot)
    }

    func reveal(_ url: URL) {
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }
}

extension Settings {
    static let fallback = Settings(
        schema_version: 2,
        screenshot: .init(png_to_jpeg_threshold_bytes: 2_097_152, jpeg_quality: 90, copy_to_clipboard: true,
                          copy_on_esc: true),
        video: .init(fps: 30, bitrate: 3_000_000, preset: "p7", tune: "hq"),
        audio: .init(enabled: true, microphone: nil, bitrate: 128_000, channels: 2),
        gif: .init(fps: 15, palette_stats_mode: "full", dither: "sierra2_4a"),
        countdown_seconds: 5,
        hide_panel_while_capturing: true,
        last_region: nil
    )
}

/// `~/Documents/RapidCap/Screenshots`, the way a Mac user reads a path.
func homeRelative(_ path: String) -> String {
    let home = FileManager.default.homeDirectoryForCurrentUser.path
    return path.hasPrefix(home) ? "~" + path.dropFirst(home.count) : path
}

/// Run blocking core work off the main thread and come back with its result.
func offMain<T: Sendable>(_ work: @escaping @Sendable () -> T) async -> T {
    await Task.detached(priority: .userInitiated) { work() }.value
}
