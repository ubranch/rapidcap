// RapidCap's own preview window content: one capture - a picture, an
// animated GIF or a video - with the gallery's actions under it. Opening a
// capture used to hand it to Preview.app or QuickTime; now it stays here.

import AppKit
import AVKit
import SwiftUI

struct PreviewRoot: View {
    let model: AppModel
    let metrics: MetricsBox
    /// Why the last copy failed; the window stays open to show it.
    @Local private var problem: String?

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 6) {
                Text(model.previewing?.lastPathComponent ?? "")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer(minLength: 6)
                if let problem {
                    Text(problem)
                        .font(.system(size: 11))
                        .foregroundStyle(.orange)
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .help(problem)
                }
            }
            .padding(.leading, metrics.value.leading)
            .padding(.trailing, 10)
            .frame(height: metrics.value.centerFromTop * 2)
            .frame(maxWidth: .infinity)

            if let url = model.previewing {
                PreviewContent(url: url)
                    // A new capture is a new view: the old one's player is
                    // dismantled (paused, released) before the next starts.
                    .id(url)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .clipShape(.rect(cornerRadius: 12))
                    .padding(.horizontal, 12)
                actions(url)
            } else {
                Spacer(minLength: 0)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .ignoresSafeArea()
        // Esc copies, then closes (the Shottr habit: shoot, Esc, paste);
        // ⌘C copies and stays; ⌘S shows the file. Real but invisible
        // buttons, because a hidden one takes no keyboard shortcut.
        .background {
            ZStack {
                Button(String(localized: "Close")) {
                    guard let url = model.previewing else { return model.closePreview() }
                    if model.settings.screenshot.copy_on_esc, !copy(url) { return }
                    model.closePreview()
                }
                .keyboardShortcut(.cancelAction)
                Button(String(localized: "Copy")) { if let url = model.previewing { _ = copy(url) } }
                    .keyboardShortcut("c", modifiers: .command)
                Button(String(localized: "Show in Finder")) { if let url = model.previewing { model.reveal(url) } }
                    .keyboardShortcut("s", modifiers: .command)
                Button(String(localized: "Edit")) { if let url = model.previewing { model.edit(url) } }
                    .keyboardShortcut("e", modifiers: [])
            }
            .opacity(0)
            .frame(width: 0, height: 0)
            .accessibilityHidden(true)
        }
        .onChange(of: model.previewing) { problem = nil }
    }

    /// The picture itself plus its file, so a chat pastes the image and
    /// Finder pastes the file; a video or GIF goes as the file. False, with
    /// the reason shown, when the clipboard did not take it.
    private func copy(_ url: URL) -> Bool {
        do {
            try copyCapture(url)
            problem = nil
            return true
        } catch {
            problem = String(localized: "Not copied: \(error.localizedDescription)")
            return false
        }
    }

    private func actions(_ url: URL) -> some View {
        HStack(spacing: 8) {
            IconButton(symbol: "doc.on.doc", help: String(localized: "Copy")) { _ = copy(url) }
            IconButton(symbol: "folder", help: String(localized: "Show in Finder")) { model.reveal(url) }
            if isStill(url) {
                IconButton(symbol: "pencil.tip.crop.circle", help: String(localized: "Edit") + " (E)") { model.edit(url) }
                IconButton(symbol: "text.viewfinder", help: String(localized: "Copy text")) { model.extractText(from: url) }
                IconButton(symbol: "pin", help: String(localized: "Pin to screen")) { model.pin(url) }
            }
            IconButton(symbol: "trash", help: String(localized: "Move to Trash")) {
                // The gallery's delete: to the Trash, then let the gallery
                // list the folder again.
                guard (try? FileManager.default.trashItem(at: url, resultingItemURL: nil)) != nil else { return }
                model.capturesVersion += 1
                model.closePreview()
            }
            Spacer(minLength: 6)
            IconButton(symbol: "arrow.up.forward.app", help: String(localized: "Open with default app")) {
                NSWorkspace.shared.open(url)
            }
        }
        .padding(.horizontal, 12)
        .frame(height: 44)
    }
}

/// A picture Copy text and Pin can read; not a video or an animated GIF.
func isStill(_ url: URL) -> Bool {
    ["png", "jpg", "jpeg"].contains(url.pathExtension.lowercased())
}

/// Clipboard copy of a capture: a still goes as PNG data and its file URL
/// on one item; anything else as the file, through the core.
@MainActor
func copyCapture(_ url: URL) throws {
    let still = ["png", "jpg", "jpeg"].contains(url.pathExtension.lowercased())
    guard still else { return try Core.copyFile(url) }
    guard let image = NSImage(contentsOf: url), let tiff = image.tiffRepresentation,
          let png = url.pathExtension.lowercased() == "png"
            ? try? Data(contentsOf: url) : NSBitmapImageRep(data: tiff)?.representation(using: .png, properties: [:])
    else { throw CoreError(message: String(localized: "the picture could not be read")) }
    let item = NSPasteboardItem()
    item.setData(png, forType: .png)
    item.setData(tiff, forType: .tiff)
    item.setString(url.absoluteString, forType: .fileURL)
    let board = NSPasteboard.general
    board.clearContents()
    guard board.writeObjects([item]) else {
        throw CoreError(message: String(localized: "the clipboard refused it"))
    }
}

/// Picks the viewer by file type: the capture kinds RapidCap saves.
private struct PreviewContent: View {
    let url: URL

    var body: some View {
        switch url.pathExtension.lowercased() {
        case "mp4", "mov", "m4v":
            VideoPlayerView(url: url)
        case "gif":
            AnimatedImageView(url: url)
        default:
            if NSImage(contentsOf: url) != nil {
                ZoomableImageView(url: url)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                Text(String(localized: "This file cannot be shown"))
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
    }
}

/// A looping GIF. SwiftUI's `Image` shows only the first frame; AppKit's
/// image view plays the frames itself, so no SwiftUI animation runs.
private struct AnimatedImageView: NSViewRepresentable {
    let url: URL

    func makeNSView(context: Context) -> NSImageView {
        let view = DraggableImageView()
        view.url = url
        view.image = NSImage(contentsOf: url)
        view.animates = true
        view.imageScaling = .scaleProportionallyUpOrDown
        view.imageAlignment = .alignCenter
        // Let SwiftUI size it; the GIF's own size must not push the window.
        view.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        view.setContentCompressionResistancePriority(.defaultLow, for: .vertical)
        return view
    }

    func updateNSView(_ view: NSImageView, context: Context) {}
}

/// A GIF view a file can be dragged out of, after the same 4 px.
private final class DraggableImageView: NSImageView, NSDraggingSource {
    var url: URL?
    private var downPoint: NSPoint?

    override func mouseDown(with event: NSEvent) { downPoint = convert(event.locationInWindow, from: nil) }

    override func mouseDragged(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        guard let down = downPoint, let url, hypot(point.x - down.x, point.y - down.y) >= 4 else { return }
        downPoint = nil
        beginFileDrag(url, event: event, from: self, at: down)
    }

    override func mouseUp(with event: NSEvent) { downPoint = nil }

    func draggingSession(_ session: NSDraggingSession,
                         sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation { .copy }
}

/// A still picture the user can zoom: pinch or Command-scroll zooms at the
/// pointer, scroll or drag pans, double-click goes between fit and 100%.
/// 100% means one image pixel per screen pixel, so the zoom scale comes from
/// the image's pixel size and the screen's backing scale, not from points.
private struct ZoomableImageView: NSViewRepresentable {
    let url: URL

    func makeNSView(context: Context) -> ZoomScrollView {
        let view = ZoomScrollView()
        view.load(url)
        return view
    }

    func updateNSView(_ view: ZoomScrollView, context: Context) {
        if view.url != url { view.load(url) }
    }
}

/// Keeps a picture smaller than the view in its center, not stuck top-left.
private final class CenteringClipView: NSClipView {
    override func constrainBoundsRect(_ proposedBounds: NSRect) -> NSRect {
        var rect = super.constrainBoundsRect(proposedBounds)
        guard let doc = documentView else { return rect }
        if rect.width > doc.frame.width {
            rect.origin.x = (doc.frame.width - rect.width) / 2
        }
        if rect.height > doc.frame.height {
            rect.origin.y = (doc.frame.height - rect.height) / 2
        }
        return rect
    }
}

private final class ZoomScrollView: NSScrollView {
    private(set) var url: URL?
    private let imageView = NSImageView()
    /// Image size in pixels; the document view gets it in points at layout.
    private var pixelSize = NSSize(width: 1, height: 1)
    /// While true, window resizes keep the picture fitted.
    private var atFit = true
    private var dragStart: NSPoint?
    /// Where the press began, until the drag is known to pan or take the file.
    private var downPoint: NSPoint?

    override init(frame: NSRect) {
        super.init(frame: frame)
        contentView = CenteringClipView()
        drawsBackground = false
        hasHorizontalScroller = true
        hasVerticalScroller = true
        autohidesScrollers = true
        allowsMagnification = true
        imageView.imageScaling = .scaleAxesIndependently
        imageView.animates = false
        documentView = imageView
        setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        setContentCompressionResistancePriority(.defaultLow, for: .vertical)
        NotificationCenter.default.addObserver(
            self, selector: #selector(didEndMagnify),
            name: NSScrollView.didEndLiveMagnifyNotification, object: self)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not used") }

    func load(_ url: URL) {
        self.url = url
        let image = NSImage(contentsOf: url)
        imageView.image = image
        if let rep = image?.representations.first, rep.pixelsWide > 0, rep.pixelsHigh > 0 {
            pixelSize = NSSize(width: rep.pixelsWide, height: rep.pixelsHigh)
        } else {
            pixelSize = image?.size ?? NSSize(width: 1, height: 1)
        }
        atFit = true
        relayout()
    }

    /// Points per pixel on this screen: 0.5 on Retina, so 100% is sharp.
    private var pointsPerPixel: CGFloat {
        1 / (window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 1)
    }

    private var fitMagnification: CGFloat {
        let doc = imageView.frame.size
        let box = contentSize
        guard doc.width > 0, doc.height > 0, box.width > 0, box.height > 0 else { return 1 }
        return min(box.width / doc.width, box.height / doc.height)
    }

    /// Sizes the document to the image in points at 100% and resets the
    /// zoom range; keeps the fit when the user has not zoomed.
    private func relayout() {
        let size = NSSize(width: pixelSize.width * pointsPerPixel,
                          height: pixelSize.height * pointsPerPixel)
        if imageView.frame.size != size { imageView.setFrameSize(size) }
        let fit = fitMagnification
        minMagnification = fit
        // At least twice fit, so a tiny image that already fits at 8x still zooms.
        maxMagnification = max(8, fit * 2)
        if atFit || magnification < fit {
            if abs(magnification - fit) > 0.0001 { magnification = fit }
            atFit = true
        }
    }

    /// Clicks on the picture come here, not to the image view (an
    /// NSControl that would eat them); the scrollers keep their own clicks.
    override func hitTest(_ point: NSPoint) -> NSView? {
        let hit = super.hitTest(point)
        return hit === imageView || hit === contentView ? self : hit
    }

    override func layout() {
        super.layout()
        relayout()
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        relayout()
    }

    @objc private func didEndMagnify(_ note: Notification) {
        atFit = abs(magnification - fitMagnification) < 0.001
    }

    private func zoom(to value: CGFloat, at point: NSPoint) {
        let target = min(max(value, minMagnification), maxMagnification)
        setMagnification(target, centeredAt: contentView.convert(point, from: self))
        atFit = abs(target - fitMagnification) < 0.001
    }

    /// Plain scroll pans (the macOS way); Command-scroll zooms at the pointer.
    override func scrollWheel(with event: NSEvent) {
        guard event.modifierFlags.contains(.command) else {
            super.scrollWheel(with: event)
            return
        }
        let delta = event.hasPreciseScrollingDeltas
            ? event.scrollingDeltaY / 200 : event.scrollingDeltaY / 10
        let point = convert(event.locationInWindow, from: nil)
        zoom(to: magnification * (1 + delta), at: point)
    }

    override func mouseDown(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        if event.clickCount == 2 {
            let full: CGFloat = 1
            let fit = fitMagnification
            // From fit go to 100%; from any zoom go back to fit. If fit is
            // already 100% or more (a small picture), go to 2x instead.
            if atFit {
                zoom(to: abs(fit - full) < 0.001 || fit > full ? fit * 2 : full, at: point)
            } else {
                zoom(to: fit, at: point)
                atFit = true
            }
            return
        }
        dragStart = point
        downPoint = point
    }

    override func mouseDragged(with event: NSEvent) {
        guard let start = dragStart else { return }
        let point = convert(event.locationInWindow, from: nil)
        // At fit any drag takes the file out; zoomed in, a plain drag pans
        // and Option-drag takes the file out. 4 px first, so a click stays one.
        if let down = downPoint, atFit || event.modifierFlags.contains(.option) {
            guard hypot(point.x - down.x, point.y - down.y) >= 4, let url else { return }
            downPoint = nil
            dragStart = nil
            beginFileDrag(url, event: event, from: self, at: down)
            return
        }
        downPoint = nil
        var origin = contentView.bounds.origin
        origin.x -= (point.x - start.x) / magnification
        origin.y -= (point.y - start.y) / magnification
        contentView.scroll(to: contentView.constrainBoundsRect(
            NSRect(origin: origin, size: contentView.bounds.size)).origin)
        reflectScrolledClipView(contentView)
        dragStart = point
    }

    override func mouseUp(with event: NSEvent) {
        dragStart = nil
        downPoint = nil
    }
}

/// Drags the saved file out to Finder, a chat, a mail. The preview stays.
@MainActor
private func beginFileDrag(_ url: URL, event: NSEvent, from view: NSView & NSDraggingSource, at point: NSPoint) {
    let item = NSDraggingItem(pasteboardWriter: url as NSURL)
    let icon = NSImage(contentsOf: url) ?? NSWorkspace.shared.icon(forFile: url.path)
    let side: CGFloat = 96
    let ratio = icon.size.width > 0 ? icon.size.height / icon.size.width : 1
    let size = ratio > 1 ? NSSize(width: side / ratio, height: side) : NSSize(width: side, height: side * ratio)
    item.setDraggingFrame(NSRect(origin: NSPoint(x: point.x - size.width / 2, y: point.y - size.height / 2), size: size),
                          contents: icon)
    view.beginDraggingSession(with: [item], event: event, source: view)
}

extension ZoomScrollView: NSDraggingSource {
    func draggingSession(_ session: NSDraggingSession,
                         sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation { .copy }
}

/// A video with the system's inline controls, playing once from the start.
/// The player is paused and dropped when the view goes - the window hid or
/// another capture replaced it - so no sound keeps playing behind it.
private struct VideoPlayerView: NSViewRepresentable {
    let url: URL

    func makeNSView(context: Context) -> AVPlayerView {
        let view = DraggablePlayerView()
        view.url = url
        view.controlsStyle = .inline
        view.videoGravity = .resizeAspect
        let player = AVPlayer(url: url)
        view.player = player
        player.play()
        return view
    }

    func updateNSView(_ view: AVPlayerView, context: Context) {}

    static func dismantleNSView(_ view: AVPlayerView, coordinator: ()) {
        view.player?.pause()
        view.player = nil
    }
}

/// A player the file can be dragged out of. A press on the picture waits for
/// 4 px of movement: then it drags the file; a release first goes back to the
/// player as an ordinary click. The controls strip keeps its own events.
private final class DraggablePlayerView: AVPlayerView, NSDraggingSource {
    var url: URL?
    /// The inline controls' height at the bottom; presses there are theirs.
    private let controlsHeight: CGFloat = 56

    override func mouseDown(with event: NSEvent) {
        let start = convert(event.locationInWindow, from: nil)
        let fromBottom = isFlipped ? bounds.maxY - start.y : start.y - bounds.minY
        guard let url, let window, fromBottom > controlsHeight else { return super.mouseDown(with: event) }
        while let next = window.nextEvent(matching: [.leftMouseDragged, .leftMouseUp]) {
            if next.type == .leftMouseUp {
                window.postEvent(next, atStart: true)
                return super.mouseDown(with: event)
            }
            let point = convert(next.locationInWindow, from: nil)
            if hypot(point.x - start.x, point.y - start.y) >= 4 {
                return beginFileDrag(url, event: next, from: self, at: start)
            }
        }
    }

    func draggingSession(_ session: NSDraggingSession,
                         sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation { .copy }
}
