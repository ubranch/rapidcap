// The pixel ruler ("Measure"): over a still of every display, hovering shows
// the same-colour run through the pointer left to right and top to bottom -
// the edge scan is the core's (`rc_measure`, crates/capture measure.rs) - as
// thin lines with "123 px" labels. A drag draws a box with "W x H". Shift
// measures outer edges (crosses the band that stopped the scan). C copies the
// box's "W x H", or the hovered run's. Esc or a right click closes.

import AppKit
import CRapidCap
import Carbon.HIToolbox

/// The core's answer: inclusive pixel coordinates of the last same-colour
/// pixel each way from the point.
struct MeasureEdges: Equatable {
    let left: Int
    let right: Int
    let top: Int
    let bottom: Int

    var width: Int { right - left + 1 }
    var height: Int { bottom - top + 1 }
    /// What C copies for a hovered run.
    var label: String { measureSizeLabel(width, height) }
}

/// `"123 px"`, as the Windows overlay draws it.
func measureDistanceLabel(_ pixels: Int) -> String { "\(pixels) px" }

/// `"40 x 7"`.
func measureSizeLabel(_ width: Int, _ height: Int) -> String { "\(width) x \(height)" }

/// The box two drag corners span, in whole pixels, both corners included.
func measureBox(_ a: (x: Int, y: Int), _ b: (x: Int, y: Int)) -> (x: Int, y: Int, width: Int, height: Int) {
    (min(a.x, b.x), min(a.y, b.y), abs(a.x - b.x) + 1, abs(a.y - b.y) + 1)
}

extension Core {
    /// The ruler's scan on a held still; nil off the picture.
    static func measure(_ still: FrozenDisplay, x: Int, y: Int, outer: Bool) -> MeasureEdges? {
        guard x >= 0, y >= 0, x < still.width, y < still.height else { return nil }
        let answer: [String: Any] = still.bytes.withUnsafeBufferPointer { buffer in
            guard let pointer = rc_measure(buffer.baseAddress, UInt32(still.stride), UInt32(still.width),
                                           UInt32(still.height), UInt32(x), UInt32(y), outer)
            else { return [:] }
            defer { rc_free(pointer) }
            return (try? JSONSerialization.jsonObject(with: Data(String(cString: pointer).utf8))) as? [String: Any] ?? [:]
        }
        guard let left = answer["left"] as? Int, let right = answer["right"] as? Int,
              let top = answer["top"] as? Int, let bottom = answer["bottom"] as? Int else { return nil }
        return MeasureEdges(left: left, right: right, top: top, bottom: bottom)
    }
}

private final class MeasureWindow: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}

@MainActor
final class MeasureController {
    private var windows: [NSWindow] = []
    private var frozen: [CGDirectDisplayID: FrozenDisplay] = [:]
    private var done: ((String?) -> Void)?
    private var generation = 0

    /// AppKit global points.
    fileprivate var cursor: CGPoint = .zero
    fileprivate var dragStart: CGPoint?
    fileprivate var outer = false
    /// The last finished drag, in its display's pixels.
    fileprivate var box: (display: CGDirectDisplayID, x: Int, y: Int, width: Int, height: Int)?

    var isOpen: Bool { done != nil }

    /// `done` gets nil when the ruler closes, or why it could not open.
    func open(done: @escaping (String?) -> Void) {
        close()
        generation += 1
        let mine = generation
        self.done = done
        Task { [weak self] in
            let frozen = await FrozenDisplay.grab(NSScreen.screens)
            guard let self, mine == self.generation, self.done != nil else { return }
            // No still at all (Screen Recording refused): nothing to measure,
            // and no blank windows left catching clicks.
            guard !frozen.isEmpty else {
                return self.close(String(localized: "Measure needs Screen Recording permission"))
            }
            self.frozen = frozen
            self.show()
        }
    }

    func close(_ problem: String? = nil) {
        generation += 1
        let finished = done
        done = nil
        frozen = [:]
        box = nil
        dragStart = nil
        if !windows.isEmpty { NSCursor.pop() }
        windows.forEach { $0.orderOut(nil) }
        windows.removeAll()
        finished?(problem)
    }

    fileprivate func display(at point: CGPoint) -> FrozenDisplay? {
        frozen.values.first { $0.frame.contains(point) }
    }

    private func show() {
        // Only displays with a still: a window without one would show
        // nothing and still swallow clicks.
        for screen in NSScreen.screens {
            guard let still = screen.displayID.flatMap({ frozen[$0] }) else { continue }
            let window = MeasureWindow(contentRect: screen.frame, styleMask: [.borderless, .nonactivatingPanel],
                                       backing: .buffered, defer: false)
            window.becomesKeyOnlyIfNeeded = false
            window.hidesOnDeactivate = false
            window.level = .screenSaver
            window.isOpaque = false
            window.backgroundColor = .clear
            window.hasShadow = false
            window.acceptsMouseMovedEvents = true
            window.sharingType = .none
            window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
            window.contentView = MeasureView(controller: self, screenFrame: screen.frame, still: still)
            window.setFrame(screen.frame, display: true)
            window.orderFrontRegardless()
            windows.append(window)
        }
        NSApp.activate(ignoringOtherApps: true)
        let mouse = NSEvent.mouseLocation
        let under = windows.first { $0.frame.contains(mouse) } ?? windows.first
        under?.makeKeyAndOrderFront(nil)
        under?.makeFirstResponder(under?.contentView)
        NSCursor.crosshair.push()
        cursor = mouse
        redraw()
    }

    fileprivate func redraw() {
        windows.forEach { $0.contentView?.needsDisplay = true }
    }

    /// The run under the pointer on its display.
    fileprivate func hovered() -> (still: FrozenDisplay, x: Int, y: Int, edges: MeasureEdges)? {
        guard let still = display(at: cursor) else { return nil }
        let (x, y) = still.local(cursor)
        guard let edges = Core.measure(still, x: x, y: y, outer: outer) else { return nil }
        return (still, x, y, edges)
    }

    /// The box from the drag start to `point`, on the start's display and
    /// clamped to it: the same box while dragging and once let go.
    fileprivate func dragBox(to point: CGPoint) -> (display: CGDirectDisplayID, x: Int, y: Int, width: Int, height: Int)? {
        guard let start = dragStart, let still = display(at: start) else { return nil }
        let clamp = { (p: (x: Int, y: Int)) in
            (x: min(max(p.x, 0), still.width - 1), y: min(max(p.y, 0), still.height - 1))
        }
        let spanned = measureBox(clamp(still.local(start)), clamp(still.local(point)))
        return (still.displayID, spanned.x, spanned.y, spanned.width, spanned.height)
    }

    fileprivate func endDrag(at point: CGPoint) {
        defer { dragStart = nil }
        guard let start = dragStart, hypot(point.x - start.x, point.y - start.y) >= 2 else { return }
        box = dragBox(to: point)
    }

    /// The box's size, else the hovered run's.
    fileprivate func copy() {
        let text: String
        if let box {
            text = measureSizeLabel(box.width, box.height)
        } else if let run = hovered() {
            text = run.edges.label
        } else {
            return
        }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }
}

private final class MeasureView: NSView {
    unowned let controller: MeasureController
    let screenFrame: CGRect
    let still: FrozenDisplay?

    init(controller: MeasureController, screenFrame: CGRect, still: FrozenDisplay?) {
        self.controller = controller
        self.screenFrame = screenFrame
        self.still = still
        super.init(frame: CGRect(origin: .zero, size: screenFrame.size))
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { true }
    override var isFlipped: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func updateTrackingAreas() {
        trackingAreas.forEach(removeTrackingArea)
        addTrackingArea(NSTrackingArea(rect: bounds, options: [.mouseMoved, .activeAlways, .inVisibleRect],
                                       owner: self))
    }

    private func moved(_ event: NSEvent) {
        controller.cursor = NSEvent.mouseLocation
        controller.outer = event.modifierFlags.contains(.shift)
        controller.redraw()
    }

    override func mouseMoved(with event: NSEvent) { moved(event) }
    override func mouseDragged(with event: NSEvent) { moved(event) }

    override func mouseDown(with event: NSEvent) {
        controller.box = nil
        controller.dragStart = NSEvent.mouseLocation
        moved(event)
    }

    override func mouseUp(with event: NSEvent) {
        controller.endDrag(at: NSEvent.mouseLocation)
        moved(event)
    }

    override func flagsChanged(with event: NSEvent) { moved(event) }
    override func rightMouseDown(with event: NSEvent) { controller.close() }

    override func keyDown(with event: NSEvent) {
        switch Int(event.keyCode) {
        case kVK_Escape: controller.close()
        case kVK_ANSI_C: controller.copy()
        default: break
        }
    }

    /// Display pixels to this view's points (top-left origin).
    private func point(_ x: Double, _ y: Double) -> CGPoint {
        guard let still else { return .zero }
        return CGPoint(x: x / still.scale, y: y / still.scale)
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let still, let context = NSGraphicsContext.current?.cgContext else { return }
        context.interpolationQuality = .none
        context.saveGState()
        // The view is flipped; the image draws upright in an unflipped space.
        context.translateBy(x: 0, y: bounds.height)
        context.scaleBy(x: 1, y: -1)
        context.draw(still.image, in: bounds)
        context.restoreGState()

        if let drag = controller.dragBox(to: controller.cursor) {
            if drag.display == still.displayID {
                drawBox(x: drag.x, y: drag.y, width: drag.width, height: drag.height)
            }
        } else if let box = controller.box, box.display == still.displayID {
            drawBox(x: box.x, y: box.y, width: box.width, height: box.height)
        } else if screenFrame.contains(controller.cursor), let run = controller.hovered() {
            drawRun(run.edges, x: run.x, y: run.y)
        }
    }

    private func drawRun(_ edges: MeasureEdges, x: Int, y: Int) {
        let mid = { (v: Int) in Double(v) + 0.5 }
        let horizontal = NSBezierPath()
        horizontal.move(to: point(Double(edges.left), mid(y)))
        horizontal.line(to: point(Double(edges.right + 1), mid(y)))
        let vertical = NSBezierPath()
        vertical.move(to: point(mid(x), Double(edges.top)))
        vertical.line(to: point(mid(x), Double(edges.bottom + 1)))
        for path in [horizontal, vertical] { strokeReadable(path) }
        let at = point(mid(x), mid(y))
        drawLabel(measureDistanceLabel(edges.width), at: CGPoint(x: at.x + 10, y: at.y + 8))
        drawLabel(measureDistanceLabel(edges.height), at: CGPoint(x: at.x + 10, y: at.y + 30))
    }

    private func drawBox(x: Int, y: Int, width: Int, height: Int) {
        let origin = point(Double(x), Double(y))
        let end = point(Double(x + width), Double(y + height))
        let rect = CGRect(x: origin.x, y: origin.y, width: end.x - origin.x, height: end.y - origin.y)
        strokeReadable(NSBezierPath(rect: rect.insetBy(dx: 0.5, dy: 0.5)))
        drawLabel(measureSizeLabel(width, height), at: CGPoint(x: rect.minX, y: rect.maxY + 6))
    }

    /// Accent over a dark outline: readable on light and dark pixels alike.
    private func strokeReadable(_ path: NSBezierPath) {
        path.lineWidth = 3
        NSColor.black.withAlphaComponent(0.6).setStroke()
        path.stroke()
        path.lineWidth = 1
        NSColor.controlAccentColor.setStroke()
        path.stroke()
    }

    /// A small dark pill with white text, kept on screen.
    private func drawLabel(_ text: String, at point: CGPoint) {
        let string = NSAttributedString(string: text, attributes: [
            .font: NSFont.monospacedSystemFont(ofSize: 11, weight: .medium),
            .foregroundColor: NSColor.white,
        ])
        let size = string.size()
        var pill = CGRect(x: point.x, y: point.y, width: size.width + 12, height: size.height + 4)
        pill.origin.x = min(max(pill.minX, 2), bounds.maxX - pill.width - 2)
        pill.origin.y = min(max(pill.minY, 2), bounds.maxY - pill.height - 2)
        NSColor.black.withAlphaComponent(0.6).setFill()
        NSBezierPath(roundedRect: pill, xRadius: pill.height / 2, yRadius: pill.height / 2).fill()
        string.draw(at: CGPoint(x: pill.minX + 6, y: pill.minY + 2))
    }
}
