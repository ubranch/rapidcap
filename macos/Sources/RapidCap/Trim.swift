// Video and GIF trim in the preview: a bar with start and end handles under
// the player, and "Save trimmed", which writes `<stem>-trimmed.<ext>` beside
// the capture through the core trim the Windows player uses (`rc_save_trimmed`:
// a stream copy when the cut starts at 0, otherwise encoded again; a GIF is
// cut into a GIF).

import AVFoundation
import ImageIO
import SwiftUI

/// The kept part of a clip, in seconds. Pure logic: the bar draws it.
struct TrimRange: Equatable {
    /// The shortest cut the handles allow: a tenth, as the clock shows.
    static let minimum = 0.1

    let duration: Double
    private(set) var from: Double = 0
    private(set) var to: Double

    init(duration: Double) {
        self.duration = max(0, duration)
        to = self.duration
    }

    /// Nothing cut away: saving would only copy the file.
    var isWhole: Bool { from <= 0 && to >= duration }
    /// Counted in whole milliseconds: 5.0 - 4.9 is a hair under 0.1 in
    /// floating point, and the shortest cut the handles allow must save.
    var canSave: Bool {
        !isWhole && Int(((to - from) * 1000).rounded()) >= Int((Self.minimum * 1000).rounded())
    }

    mutating func setFrom(_ seconds: Double) {
        from = min(max(0, seconds), max(0, to - Self.minimum))
    }

    mutating func setTo(_ seconds: Double) {
        to = max(min(duration, seconds), min(duration, from + Self.minimum))
    }
}

/// `00:02.1`: a trim point to the tenth, rounded down so it never claims a
/// frame past the one under the handle. The Windows player's `trim_clock`.
func trimClock(_ seconds: Double) -> String {
    let tenths = Int((max(0, seconds) * 10).rounded(.down))
    let (whole, tenth) = (tenths / 10, tenths % 10)
    let (hours, minutes, rest) = (whole / 3600, (whole / 60) % 60, whole % 60)
    return hours > 0
        ? String(format: "%d:%02d:%02d.%d", hours, minutes, rest, tenth)
        : String(format: "%02d:%02d.%d", minutes, rest, tenth)
}

/// A GIF's length: the sum of its frame delays.
func gifDuration(_ url: URL) -> Double? {
    guard let source = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
    let count = CGImageSourceGetCount(source)
    guard count > 1 else { return nil }
    return (0..<count).reduce(0.0) { total, index in
        let properties = CGImageSourceCopyPropertiesAtIndex(source, index, nil) as? [CFString: Any]
        let gif = properties?[kCGImagePropertyGIFDictionary] as? [CFString: Any]
        let delay = gif?[kCGImagePropertyGIFUnclampedDelayTime] as? Double
            ?? gif?[kCGImagePropertyGIFDelayTime] as? Double ?? 0.1
        return total + (delay > 0 ? delay : 0.1)
    }
}

/// The clip's length, for the bar; nil when it cannot be read.
func clipDuration(_ url: URL) async -> Double? {
    if url.pathExtension.lowercased() == "gif" { return gifDuration(url) }
    guard let time = try? await AVURLAsset(url: url).load(.duration), time.isNumeric else { return nil }
    let seconds = time.seconds
    return seconds > 0 ? seconds : nil
}

/// Clips RapidCap can trim: its own video and GIF captures.
func isTrimmable(_ url: URL) -> Bool {
    ["mp4", "gif"].contains(url.pathExtension.lowercased())
}

struct TrimBar: View {
    let url: URL
    let model: AppModel
    @Local private var range: TrimRange?
    @Local private var busy = false
    @Local private var status: String?

    private let handle: CGFloat = 8

    var body: some View {
        HStack(spacing: 8) {
            if let range {
                track(range)
                Text(String(localized: "Trim \(trimClock(range.from)) – \(trimClock(range.to))"))
                    .font(.system(size: 11).monospacedDigit())
                    .foregroundStyle(.secondary)
                    .fixedSize()
                Button(String(localized: "Save trimmed")) { save(range) }
                    .controlSize(.small)
                    .disabled(busy || !range.canSave)
            } else {
                Spacer(minLength: 0)
            }
            if let status {
                Text(status)
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .help(status)
            }
        }
        .padding(.horizontal, 12)
        .frame(height: 32)
        .task(id: url) {
            range = await clipDuration(url).map { TrimRange(duration: $0) }
        }
    }

    /// The whole clip as a thin line, the kept part in the accent colour,
    /// and a handle at each end that drags along it.
    private func track(_ range: TrimRange) -> some View {
        GeometryReader { proxy in
            let width = max(1, proxy.size.width - handle)
            let x = { (seconds: Double) in handle / 2 + width * seconds / max(range.duration, 0.001) }
            let seconds = { (point: CGFloat) in Double((point - handle / 2) / width) * range.duration }
            ZStack(alignment: .leading) {
                Capsule().fill(.secondary.opacity(0.3)).frame(height: 3)
                Capsule().fill(Color.accentColor)
                    .frame(width: max(0, x(range.to) - x(range.from)), height: 3)
                    .offset(x: x(range.from))
                knob(at: x(range.from)) { self.range?.setFrom(seconds($0)) }
                knob(at: x(range.to)) { self.range?.setTo(seconds($0)) }
            }
            .frame(maxHeight: .infinity)
            .coordinateSpace(name: "trim")
        }
        .frame(height: 20)
        .disabled(busy)
    }

    private func knob(at x: CGFloat, moved: @escaping (CGFloat) -> Void) -> some View {
        RoundedRectangle(cornerRadius: 2)
            .fill(.white)
            .frame(width: handle, height: 16)
            .shadow(radius: 1)
            .offset(x: x - handle / 2)
            .gesture(DragGesture(minimumDistance: 0, coordinateSpace: .named("trim"))
                .onChanged { moved($0.location.x) })
    }

    private func save(_ range: TrimRange) {
        guard !busy, range.canSave else { return }
        busy = true
        status = nil
        let url = url
        // Quit waits for the trim, so FFmpeg's file is renamed into place.
        model.beginWork()
        Task {
            let result = await offMain { Result { try Core.saveTrimmed(url, from: range.from, to: range.to) } }
            model.endWork()
            busy = false
            switch result {
            case let .success(saved):
                model.capturesVersion += 1
                status = String(localized: "Saved \(saved.lastPathComponent)")
            case let .failure(problem):
                status = String(localized: "Trim failed: \(problem.localizedDescription)")
            }
        }
    }
}
