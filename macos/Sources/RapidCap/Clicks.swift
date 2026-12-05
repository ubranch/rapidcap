// "Show clicks": while a video or GIF records, each mouse click draws a short
// accent ring at the cursor. The rings live in a click-through window over the
// recorded region that, unlike the frame and the HUD, is shareable, and the
// ScreenCaptureKit recorder lets that one window of ours into the picture.
// Clicks come from an NSEvent global monitor (no event tap, no Accessibility
// prompt), plus a local one for clicks on RapidCap's own windows.

import AppKit
import QuartzCore

/// One ring's look over its life: `progress` 0...1 of `ClickRing.duration`.
enum ClickRing {
    static let duration = 0.35
    static let startRadius = 8.0
    static let endRadius = 22.0

    /// Radius grows with an ease-out; the ring fades out linearly.
    static func look(at progress: Double) -> (radius: Double, opacity: Double) {
        let t = min(max(progress, 0), 1)
        let eased = 1 - (1 - t) * (1 - t)
        return (startRadius + (endRadius - startRadius) * eased, 1 - t)
    }
}

@MainActor
final class ClickHighlighter {
    private var window: NSPanel?
    private var monitors: [Any] = []

    /// The ring window's id, for the recorder to let into the picture.
    var windowID: CGWindowID? { window.map { CGWindowID($0.windowNumber) } }

    /// Cover `rect` (AppKit global points) and start listening.
    func show(over rect: CGRect) {
        close()
        let panel = NSPanel(contentRect: rect, styleMask: [.borderless, .nonactivatingPanel],
                            backing: .buffered, defer: false)
        panel.level = .statusBar
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = false
        panel.ignoresMouseEvents = true
        // Shareable on purpose: the rings belong in the recording.
        panel.sharingType = .readOnly
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
        panel.hidesOnDeactivate = false
        let view = NSView(frame: CGRect(origin: .zero, size: rect.size))
        view.wantsLayer = true
        panel.contentView = view
        panel.setFrame(rect, display: false)
        panel.orderFrontRegardless()
        window = panel
        listen()
    }

    /// Paused: no rings, and none left fading, so a click made while paused
    /// never shows in what is recorded after the resume.
    func pause() {
        removeMonitors()
        window?.contentView?.layer?.sublayers?.forEach { $0.removeFromSuperlayer() }
    }

    func resume() {
        guard window != nil, monitors.isEmpty else { return }
        listen()
    }

    private func listen() {
        let kinds: NSEvent.EventTypeMask = [.leftMouseDown, .rightMouseDown, .otherMouseDown]
        if let global = NSEvent.addGlobalMonitorForEvents(matching: kinds, handler: { [weak self] _ in
            MainActor.assumeIsolated { self?.ring(at: NSEvent.mouseLocation) }
        }) {
            monitors.append(global)
        }
        if let local = NSEvent.addLocalMonitorForEvents(matching: kinds, handler: { [weak self] event in
            MainActor.assumeIsolated { self?.ring(at: NSEvent.mouseLocation) }
            return event
        }) {
            monitors.append(local)
        }
    }

    private func removeMonitors() {
        monitors.forEach(NSEvent.removeMonitor)
        monitors.removeAll()
    }

    func close() {
        removeMonitors()
        window?.orderOut(nil)
        window = nil
    }

    /// One ring at `point` (AppKit global points); clicks outside the
    /// recorded region draw nothing.
    private func ring(at point: CGPoint) {
        guard let window, let layer = window.contentView?.layer, window.frame.contains(point) else { return }
        let local = CGPoint(x: point.x - window.frame.minX, y: point.y - window.frame.minY)
        let shape = CAShapeLayer()
        let end = ClickRing.look(at: 1), start = ClickRing.look(at: 0)
        shape.path = CGPath(ellipseIn: CGRect(x: -end.radius, y: -end.radius,
                                              width: end.radius * 2, height: end.radius * 2), transform: nil)
        shape.position = local
        shape.fillColor = nil
        shape.strokeColor = NSColor.controlAccentColor.cgColor
        shape.lineWidth = 3
        shape.opacity = 0
        layer.addSublayer(shape)

        let scale = CABasicAnimation(keyPath: "transform.scale")
        scale.fromValue = start.radius / end.radius
        scale.toValue = 1
        scale.timingFunction = CAMediaTimingFunction(name: .easeOut)
        let fade = CABasicAnimation(keyPath: "opacity")
        fade.fromValue = start.opacity
        fade.toValue = end.opacity
        let group = CAAnimationGroup()
        group.animations = [scale, fade]
        group.duration = ClickRing.duration
        CATransaction.begin()
        CATransaction.setCompletionBlock { shape.removeFromSuperlayer() }
        shape.add(group, forKey: "click")
        CATransaction.commit()
    }
}
