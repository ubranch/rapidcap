// Copy text: Apple Vision reads a picked region (or a saved picture) and the
// clipboard gets its text, or the payload of a QR code / barcode in it. No
// image is saved for it.

import AppKit
import SwiftUI
import Vision

/// What a picture yields, in the order Copy text prefers it.
enum Extracted: Sendable, Equatable {
    /// A QR code or barcode payload; `qr` tells the two toasts apart.
    case code(String, qr: Bool)
    case text(String, lines: Int)
    case nothing
    case failed(String)
}

/// One recognised line: its text and its box in Vision's normalised space
/// (origin bottom-left, 0...1).
struct TextLine: Equatable {
    let text: String
    let box: CGRect
}

enum Extract {
    /// Reads `image` off the main thread: barcodes first, then text.
    static func run(_ image: CGImage) async -> Extracted {
        await Task.detached(priority: .userInitiated) { read(image) }.value
    }

    private static func read(_ image: CGImage) -> Extracted {
        let codes = VNDetectBarcodesRequest()
        let text = VNRecognizeTextRequest()
        text.recognitionLevel = .accurate
        text.usesLanguageCorrection = true
        text.automaticallyDetectsLanguage = true
        do {
            try VNImageRequestHandler(cgImage: image).perform([codes, text])
        } catch {
            return .failed(error.localizedDescription)
        }
        let found = (codes.results ?? []).compactMap { code in
            code.payloadStringValue.map { (payload: $0, qr: code.symbology == .qr) }
        }
        if let first = found.first(where: \.qr) ?? found.first, !first.payload.isEmpty {
            return .code(first.payload, qr: first.qr)
        }
        let lines = (text.results ?? []).compactMap { observation in
            observation.topCandidates(1).first.map { TextLine(text: $0.string, box: observation.boundingBox) }
        }
        let joined = joinLines(lines)
        guard !joined.isEmpty else { return .nothing }
        return .text(joined, lines: joined.split(separator: "\n", omittingEmptySubsequences: false).count)
    }

    /// The lines in reading order, one per row: top to bottom, and left to
    /// right where Vision split one row into pieces (columns, table cells).
    /// Pieces whose vertical centres are within half a line of each other
    /// share a row, joined by a space.
    static func joinLines(_ lines: [TextLine]) -> String {
        let kept = lines
            .map { TextLine(text: $0.text.trimmingCharacters(in: .whitespaces), box: $0.box) }
            .filter { !$0.text.isEmpty }
            .sorted { $0.box.midY > $1.box.midY }
        var rows: [[TextLine]] = []
        for line in kept {
            if let last = rows.last?.first,
               abs(last.box.midY - line.box.midY) < min(last.box.height, line.box.height) / 2 {
                rows[rows.count - 1].append(line)
            } else {
                rows.append([line])
            }
        }
        return rows
            .map { $0.sorted { $0.box.minX < $1.box.minX }.map(\.text).joined(separator: " ") }
            .joined(separator: "\n")
    }

    /// Whether a payload opens in a browser: a web or mail link.
    static func link(_ payload: String) -> URL? {
        let trimmed = payload.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let url = URL(string: trimmed), let scheme = url.scheme?.lowercased(),
              ["http", "https", "mailto"].contains(scheme) else { return nil }
        return url
    }
}

// MARK: model

extension AppModel {
    /// Copy text on a picked region: the still's pixels, or the live screen
    /// after a countdown.
    func extractText(_ pick: Pick) {
        state = .finalizing(.text)
        let board = NSPasteboard.general.changeCount
        Task { [weak self] in
            var image = pick.image
            if image == nil {
                image = await FrozenDisplay.live(pick.points)?.image
            }
            let result = if let image { await Extract.run(image) }
                else { Extracted.failed(String(localized: "the screen could not be read")) }
            guard let self else { return }
            if case .finalizing(.text) = self.state {
                self.state = .idle
                self.restorePanel()
            }
            self.deliver(result, board: board)
        }
    }

    /// Copy text on a saved picture, from the preview.
    func extractText(from url: URL) {
        let board = NSPasteboard.general.changeCount
        Task { [weak self] in
            let result: Extracted
            if let source = CGImageSourceCreateWithURL(url as CFURL, nil),
               let image = CGImageSourceCreateImageAtIndex(source, 0, nil) {
                result = await Extract.run(image)
            } else {
                result = .failed(String(localized: "the picture could not be read"))
            }
            self?.deliver(result, board: board)
        }
    }

    /// The clipboard and the toast for one result. `board` is the
    /// clipboard's change count when the read began: if something else was
    /// copied meanwhile, that copy is newer and stays.
    private func deliver(_ result: Extracted, board count: Int) {
        func put(_ string: String) -> Bool {
            let board = NSPasteboard.general
            guard board.changeCount == count else { return false }
            board.clearContents()
            return board.setString(string, forType: .string)
        }
        let copies = switch result { case .code, .text: true; default: false }
        if copies, NSPasteboard.general.changeCount != count {
            return toast.show(String(localized: "Not copied: the clipboard changed meanwhile"))
        }
        switch result {
        case let .code(payload, qr):
            guard put(payload) else { return toast.show(String(localized: "Not copied: the clipboard refused it")) }
            toast.show(qr ? String(localized: "QR copied") : String(localized: "Barcode copied"),
                       open: Extract.link(payload))
        case let .text(text, lines):
            guard put(text) else { return toast.show(String(localized: "Not copied: the clipboard refused it")) }
            toast.show(String(localized: "Text copied (\(lines) lines)"))
        case .nothing:
            toast.show(String(localized: "No text found"))
        case let .failed(problem):
            toast.show(String(localized: "Text not read: \(problem)"))
        }
    }
}

// MARK: toast

/// A short note at the bottom of the screen under the pointer, gone after a
/// few seconds; a link gets an Open button. Never in a screenshot.
@MainActor
final class ToastController {
    private var window: NSPanel?
    private var hideTask: Task<Void, Never>?

    func show(_ message: String, open link: URL? = nil) {
        close()
        let mouse = NSEvent.mouseLocation
        let screen = NSScreen.screens.first { $0.frame.contains(mouse) } ?? NSScreen.main
        let visible = screen?.visibleFrame ?? .zero
        let host = NSHostingView(rootView: ToastView(message: message, link: link) { [weak self] in
            if let link { NSWorkspace.shared.open(link) }
            self?.close()
        })
        let size = host.fittingSize
        let frame = CGRect(x: visible.midX - size.width / 2, y: visible.minY + 48,
                           width: size.width, height: size.height)
        let panel = NSPanel(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel],
                            backing: .buffered, defer: false)
        panel.level = .statusBar
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = false
        panel.sharingType = .none
        panel.hidesOnDeactivate = false
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
        panel.contentView = host
        panel.setFrame(frame, display: true)
        panel.orderFrontRegardless()
        window = panel
        // Long enough to reach for the Open button.
        let seconds = link == nil ? 2.5 : 6
        hideTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(seconds))
            if !Task.isCancelled { self?.close() }
        }
    }

    func close() {
        hideTask?.cancel()
        hideTask = nil
        window?.orderOut(nil)
        window = nil
    }
}

private struct ToastView: View {
    let message: String
    let link: URL?
    let open: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            Text(message)
                .font(.system(size: 12, weight: .medium))
                .lineLimit(1)
            if link != nil {
                Button(String(localized: "Open"), action: open)
                    .buttonStyle(.glassProminent)
                    .controlSize(.small)
            }
        }
        .padding(.horizontal, 14)
        .frame(height: 34)
        .glassEffect(.regular, in: .capsule)
        .padding(8)
    }
}
