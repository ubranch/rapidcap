// Pin to screen: a picture in a borderless window above everything, at 1:1
// in points. Drag it anywhere; scroll or pinch scales it 10%...400%; Esc or a
// double-click closes it; right-click has Copy, Save as and Close. Several
// pins can be up at once, and none of them lands in a RapidCap capture.

import AppKit
import UniformTypeIdentifiers

extension AppModel {
    /// Pin on a picked region: the still's pixels, or the live screen after
    /// a countdown.
    func pinPick(_ pick: Pick) {
        // Busy until the picture is in: a capture started meanwhile could hide
        // the panel, and this pin would show it again.
        state = .finalizing(.pin)
        Task { [weak self] in
            var shot: (image: CGImage, scale: CGFloat)?
            if let image = pick.image {
                shot = (image, CGFloat(image.width) / max(pick.points.width, 1))
            } else {
                shot = await FrozenDisplay.live(pick.points)
            }
            guard let self else { return }
            if case .finalizing(.pin) = self.state {
                self.state = .idle
                self.restorePanel()
            }
            guard let shot else { return self.toast.show(String(localized: "Not pinned: the screen could not be read")) }
            self.pins.show(shot.image, scale: shot.scale, at: pick.points)
        }
    }

    /// Pin on a saved picture, from the preview: centred on the screen under
    /// the pointer, at the pixels' size on that screen.
    func pin(_ url: URL) {
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
              let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
        else { return toast.show(String(localized: "Not pinned: the picture could not be read")) }
        let mouse = NSEvent.mouseLocation
        let screen = NSScreen.screens.first { $0.frame.contains(mouse) } ?? NSScreen.main
        let scale = screen?.backingScaleFactor ?? 2
        let size = CGSize(width: CGFloat(image.width) / scale, height: CGFloat(image.height) / scale)
        let visible = screen?.visibleFrame ?? CGRect(origin: .zero, size: size)
        let rect = CGRect(x: visible.midX - size.width / 2, y: visible.midY - size.height / 2,
                          width: size.width, height: size.height)
        pins.show(image, scale: scale, at: rect)
    }
}

@MainActor
final class PinController {
    private var windows: [PinWindow] = []

    func show(_ image: CGImage, scale: CGFloat, at rect: CGRect) {
        let window = PinWindow(image: image, scale: scale, rect: rect) { [weak self] closed in
            self?.windows.removeAll { $0 === closed }
        }
        windows.append(window)
        window.orderFrontRegardless()
        window.makeKey()
    }
}

/// Key without activating the app, so Esc reaches the pin under the pointer.
private final class PinWindow: NSPanel {
    private let image: CGImage
    /// The picture's size at 100%, in points.
    private let base: CGSize
    private var zoom: CGFloat = 1
    private let onClose: (PinWindow) -> Void

    init(image: CGImage, scale: CGFloat, rect: CGRect, onClose: @escaping (PinWindow) -> Void) {
        self.image = image
        self.onClose = onClose
        base = CGSize(width: CGFloat(image.width) / scale, height: CGFloat(image.height) / scale)
        let frame = CGRect(origin: rect.origin, size: base)
        super.init(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        level = .floating
        isOpaque = false
        backgroundColor = .clear
        hasShadow = true
        isMovableByWindowBackground = true
        hidesOnDeactivate = false
        isReleasedWhenClosed = false
        becomesKeyOnlyIfNeeded = false
        // Out of RapidCap's own captures, the same as the HUD and the overlay.
        sharingType = .none
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        let view = PinView(image: image)
        view.window_ = self
        contentView = view
        setFrame(frame, display: true)
    }

    override var canBecomeKey: Bool { true }

    override func cancelOperation(_ sender: Any?) { close() }

    override func keyDown(with event: NSEvent) {
        if event.keyCode == 53 { close() } else { super.keyDown(with: event) }
    }

    override func close() {
        super.close()
        onClose(self)
    }

    /// Scales about `anchor` (window coordinates), which stays put.
    func scale(by factor: CGFloat, about anchor: CGPoint) {
        let next = min(max(zoom * factor, 0.1), 4)
        guard next != zoom else { return }
        let old = frame
        let size = CGSize(width: (base.width * next).rounded(), height: (base.height * next).rounded())
        let fx = anchor.x / max(old.width, 1), fy = anchor.y / max(old.height, 1)
        let origin = CGPoint(x: old.minX + anchor.x - size.width * fx, y: old.minY + anchor.y - size.height * fy)
        zoom = next
        setFrame(CGRect(origin: origin, size: size), display: true)
    }

    @objc func copyPicture() {
        let rep = NSBitmapImageRep(cgImage: image)
        guard let png = rep.representation(using: .png, properties: [:]) else { return }
        let board = NSPasteboard.general
        board.clearContents()
        board.setData(png, forType: .png)
        if let tiff = rep.tiffRepresentation { board.setData(tiff, forType: .tiff) }
    }

    @objc func saveAs() {
        let panel = NSSavePanel()
        panel.allowedContentTypes = [.png]
        panel.nameFieldStringValue = "Pin.png"
        NSApp.activate()
        // The picture, not the pin: a pin closed while the panel is open
        // still gets saved.
        let image = self.image
        panel.begin { response in
            guard response == .OK, let url = panel.url,
                  let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])
            else { return }
            try? png.write(to: url)
        }
    }

    @objc func closePin() { close() }
}

private final class PinView: NSView {
    private let image: CGImage
    weak var window_: PinWindow?

    init(image: CGImage) {
        self.image = image
        super.init(frame: .zero)
        wantsLayer = true
        layer?.contents = image
        layer?.contentsGravity = .resize
        layer?.magnificationFilter = .nearest
        layer?.borderWidth = 1
        layer?.borderColor = NSColor.separatorColor.cgColor
    }

    required init?(coder: NSCoder) { nil }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func mouseDown(with event: NSEvent) {
        if event.clickCount == 2 { window_?.close() } else { super.mouseDown(with: event) }
    }

    override func scrollWheel(with event: NSEvent) {
        let delta = event.hasPreciseScrollingDeltas ? event.scrollingDeltaY / 100 : event.scrollingDeltaY / 10
        guard delta != 0 else { return }
        window_?.scale(by: 1 + max(min(delta, 0.5), -0.5), about: convert(event.locationInWindow, from: nil))
    }

    override func magnify(with event: NSEvent) {
        window_?.scale(by: 1 + event.magnification, about: convert(event.locationInWindow, from: nil))
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let menu = NSMenu()
        for (title, action) in [(String(localized: "Copy"), #selector(PinWindow.copyPicture)),
                                (String(localized: "Save as…"), #selector(PinWindow.saveAs)),
                                (String(localized: "Close"), #selector(PinWindow.closePin))] {
            menu.addItem(withTitle: title, action: action, keyEquivalent: "").target = window_
        }
        return menu
    }
}
