// Region and window selection: one borderless window per display showing a
// still of that display, dimmed, with the selection cut out of the dim. The
// still is what gets saved, and a loupe reads its pixels.

import AppKit
import Carbon.HIToolbox

/// What the user picked, in both coordinate systems the app needs: AppKit
/// points for the frame and HUD windows, core pixels for the capture.
struct Pick: Sendable {
    /// AppKit global points, bottom-left origin.
    let points: CGRect
    let processName: String?
    /// Exact core pixels, when known up front (Repeat area): no round trip
    /// through points, so the size comes back identical.
    var exact: PixelRect? = nil
    /// The display the pick was cut from, and the pick in its own pixels:
    /// what Repeat area stores.
    var display: CGDirectDisplayID? = nil
    var local: PixelRect? = nil
    /// The picked pixels themselves, cut from the still: what Copy text
    /// reads and a pin shows. Nil when nothing was held (a delayed shot).
    var image: CGImage? = nil

    var pixels: PixelRect {
        if let exact { return exact }
        let primary = NSScreen.screens.first
        let height = primary?.frame.maxY ?? 0
        let scale = primary?.backingScaleFactor ?? 2
        let top = height - points.maxY
        return PixelRect(
            x: Int32((points.minX * scale).rounded()),
            y: Int32((top * scale).rounded()),
            width: UInt32((points.width * scale).rounded()),
            height: UInt32((points.height * scale).rounded())
        )
    }
}

/// Core Graphics top-left points to AppKit bottom-left points.
func appKitRect(fromCG rect: CGRect) -> CGRect {
    let height = NSScreen.screens.first?.frame.maxY ?? 0
    return CGRect(x: rect.minX, y: height - rect.maxY, width: rect.width, height: rect.height)
}

/// A non-activating panel: it takes the keyboard the moment it is ordered
/// front, without waiting for the app to activate. A hotkey arrives while
/// another app is active, and macOS activates the app later or not at all,
/// so a plain window lost the first Esc, Return or arrow to that app.
private final class KeyWindow: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}

@MainActor
final class OverlayController {
    private var windows: [NSWindow] = []
    private var done: ((Pick?) -> Void)?
    fileprivate var pickWindow = false
    fileprivate var dragStart: CGPoint?
    fileprivate var selection: CGRect?
    fileprivate var hovered: (rect: CGRect, name: String)?
    fileprivate var frozen: [CGDirectDisplayID: FrozenDisplay] = [:]
    /// The pointer in AppKit global points; arrow keys move it by a pixel.
    fileprivate var cursor: CGPoint = .zero
    fileprivate var dragging = false
    /// Space held during a drag: the whole rect moves instead of its corner.
    fileprivate var moving = false
    /// Bumped by every open and close, so a still that arrives after the
    /// selection was cancelled opens nothing.
    private var generation = 0

    /// Whether the pick is a screenshot, cut from the still. A recording
    /// does not use it, so nothing is held for it.
    private var holdsStill = true
    /// The still is cut for the pick (Copy text, Pin) but not held in the
    /// core: nothing there would ever read it.
    private var cutOnly = false

    func open(pickWindow: Bool, holdsStill: Bool, cutOnly: Bool = false, done: @escaping (Pick?) -> Void) {
        close()
        generation += 1
        let mine = generation
        self.holdsStill = holdsStill
        self.cutOnly = cutOnly
        self.pickWindow = pickWindow
        self.done = done
        dragStart = nil
        selection = nil
        hovered = nil
        dragging = false
        moving = false
        Task { [weak self] in
            let frozen = await FrozenDisplay.grab(NSScreen.screens)
            guard let self, mine == self.generation, self.done != nil else { return }
            self.frozen = frozen
            self.show()
        }
    }

    fileprivate func display(at point: CGPoint) -> FrozenDisplay? {
        frozen.values.first { $0.frame.contains(point) }
    }

    private func show() {
        for screen in NSScreen.screens {
            let window = KeyWindow(contentRect: screen.frame, styleMask: [.borderless, .nonactivatingPanel],
                                   backing: .buffered, defer: false)
            window.becomesKeyOnlyIfNeeded = false
            window.hidesOnDeactivate = false
            window.level = .screenSaver
            window.isOpaque = false
            window.backgroundColor = .clear
            window.hasShadow = false
            window.ignoresMouseEvents = false
            window.acceptsMouseMovedEvents = true
            window.sharingType = .none
            window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
            window.contentView = OverlayView(controller: self, screenFrame: screen.frame,
                                             still: screen.displayID.flatMap { frozen[$0]?.image })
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
        if pickWindow { updateHover(at: mouse) }
        redraw()
    }

    func close() {
        generation += 1
        frozen = [:]
        guard !windows.isEmpty else { return }
        NSCursor.pop()
        windows.forEach { $0.orderOut(nil) }
        windows.removeAll()
    }

    fileprivate func finish(_ pick: Pick?) {
        let done = self.done
        self.done = nil
        // The still under the pick becomes the screenshot's source; the
        // core captures live when the pick leaves it or nothing is held.
        Core.releaseFrozen()
        var pick = pick
        if let picked = pick,
           let still = display(at: CGPoint(x: picked.points.midX, y: picked.points.midY)),
           let local = still.localPixels(picked.points) {
            if holdsStill, !cutOnly {
                pick = still.hold(local, processName: picked.processName)
            } else {
                // Display and local pixels still go along, so Repeat last
                // region remembers a delayed or recorded pick too; the pick's
                // points stay as drawn, so the shot is the same.
                var kept = still.pick(local, processName: picked.processName, withImage: holdsStill)
                kept = Pick(points: picked.points, processName: picked.processName,
                            display: kept.display, local: kept.local, image: kept.image)
                pick = kept
            }
        }
        close()
        done?(pick)
    }

    /// Moves the pointer by whole display pixels, the way arrow keys nudge
    /// in Shottr: during a drag that moves the active corner.
    fileprivate func nudge(dx: Int, dy: Int) {
        let scale = display(at: cursor)?.scale ?? NSScreen.main?.backingScaleFactor ?? 2
        var next = CGPoint(x: cursor.x + CGFloat(dx) / scale, y: cursor.y - CGFloat(dy) / scale)
        if let screen = NSScreen.screens.first(where: { $0.frame.contains(cursor) })?.frame {
            next.x = min(max(next.x, screen.minX), screen.maxX - 1 / scale)
            next.y = min(max(next.y, screen.minY + 1 / scale), screen.maxY)
        }
        cursor = next
        let top = (NSScreen.screens.first?.frame.maxY ?? 0) - next.y
        CGWarpMouseCursorPosition(CGPoint(x: next.x, y: top))
        if dragging { drag(to: next) } else { redraw() }
    }

    /// The selection from the drag start to `point`, kept on the display the
    /// drag began on: the recorder captures one display, so a region across
    /// two would lose its other half. With Space held the rect moves whole.
    fileprivate func drag(to mouse: CGPoint) {
        guard let start = dragStart else { return }
        let screen = NSScreen.screens.first { $0.frame.contains(start) }?.frame ?? .zero
        if moving, let selection {
            let dx = mouse.x - cursor.x, dy = mouse.y - cursor.y
            var moved = selection.offsetBy(dx: dx, dy: dy)
            moved.origin.x = min(max(moved.minX, screen.minX), screen.maxX - moved.width)
            moved.origin.y = min(max(moved.minY, screen.minY), screen.maxY - moved.height)
            dragStart = CGPoint(x: start.x + moved.minX - selection.minX, y: start.y + moved.minY - selection.minY)
            self.selection = moved
            cursor = mouse
            redraw()
            return
        }
        cursor = mouse
        let point = CGPoint(x: min(max(mouse.x, screen.minX), screen.maxX),
                            y: min(max(mouse.y, screen.minY), screen.maxY))
        selection = CGRect(
            x: min(start.x, point.x), y: min(start.y, point.y),
            width: abs(point.x - start.x), height: abs(point.y - start.y)
        )
        redraw()
    }

    fileprivate func commit() {
        guard let selection, selection.width >= 8, selection.height >= 8 else {
            dragStart = nil
            dragging = false
            self.selection = nil
            redraw()
            return
        }
        // Not `integral`: on Retina a pixel is half a point, and whole points
        // would undo a one-pixel nudge. The still rounds to its own pixels.
        finish(Pick(points: selection, processName: nil))
    }

    /// `#RRGGBB` under the pointer, from the still.
    fileprivate func hexAtCursor() -> (x: Int, y: Int, hex: String)? {
        guard let still = display(at: cursor) else { return nil }
        let (x, y) = still.local(cursor)
        return still.hex(x: x, y: y).map { (x, y, $0) }
    }

    fileprivate func redraw() {
        windows.forEach { $0.contentView?.needsDisplay = true }
    }

    fileprivate func updateHover(at point: CGPoint) {
        hovered = Self.window(at: point)
        redraw()
    }

    /// The topmost ordinary window under a point, excluding our own.
    private static func window(at point: CGPoint) -> (rect: CGRect, name: String)? {
        let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
        guard let list = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] else {
            return nil
        }
        let ownPid = ProcessInfo.processInfo.processIdentifier
        for info in list {
            guard (info[kCGWindowLayer as String] as? Int) == 0,
                  (info[kCGWindowOwnerPID as String] as? Int32) != ownPid,
                  let boundsDict = info[kCGWindowBounds as String] as? NSDictionary,
                  let bounds = CGRect(dictionaryRepresentation: boundsDict),
                  bounds.width > 40, bounds.height > 40
            else { continue }
            let rect = appKitRect(fromCG: bounds)
            if rect.contains(point) {
                return (rect, info[kCGWindowOwnerName as String] as? String ?? "Window")
            }
        }
        return nil
    }
}

private final class OverlayView: NSView {
    unowned let controller: OverlayController
    let screenFrame: CGRect
    let still: CGImage?

    init(controller: OverlayController, screenFrame: CGRect, still: CGImage?) {
        self.controller = controller
        self.screenFrame = screenFrame
        self.still = still
        super.init(frame: CGRect(origin: .zero, size: screenFrame.size))
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func updateTrackingAreas() {
        trackingAreas.forEach(removeTrackingArea)
        addTrackingArea(NSTrackingArea(
            rect: bounds,
            options: [.mouseMoved, .activeAlways, .inVisibleRect],
            owner: self
        ))
    }

    private func global(_ event: NSEvent) -> CGPoint { NSEvent.mouseLocation }

    override func mouseMoved(with event: NSEvent) {
        controller.cursor = global(event)
        if controller.pickWindow { controller.updateHover(at: global(event)) } else { controller.redraw() }
    }

    override func mouseDown(with event: NSEvent) {
        if controller.pickWindow { return }
        controller.cursor = global(event)
        controller.dragStart = global(event)
        controller.dragging = true
        controller.selection = nil
    }

    override func mouseDragged(with event: NSEvent) {
        guard !controller.pickWindow, controller.dragStart != nil else { return }
        controller.drag(to: global(event))
    }

    override func mouseUp(with event: NSEvent) {
        if controller.pickWindow {
            if let hovered = controller.hovered {
                controller.finish(Pick(points: hovered.rect, processName: hovered.name))
            }
            return
        }
        controller.commit()
    }

    override func keyDown(with event: NSEvent) {
        // The event's flags and the live ones: either way Shift counts.
        let flags = event.modifierFlags.union(NSEvent.modifierFlags).intersection(.deviceIndependentFlagsMask)
        let step = flags.contains(.shift) ? 10 : 1
        switch Int(event.keyCode) {
        case kVK_Escape: controller.finish(nil)
        case kVK_Return, kVK_ANSI_KeypadEnter: if !controller.pickWindow { controller.commit() }
        case kVK_LeftArrow: controller.nudge(dx: -step, dy: 0)
        case kVK_RightArrow: controller.nudge(dx: step, dy: 0)
        case kVK_UpArrow: controller.nudge(dx: 0, dy: -step)
        case kVK_DownArrow: controller.nudge(dx: 0, dy: step)
        case kVK_Space: if controller.dragging { controller.moving = true }
        case kVK_ANSI_C:
            // Copies the colour and stays: picking a colour is not a capture.
            guard !controller.pickWindow, let sample = controller.hexAtCursor() else { return }
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(sample.hex, forType: .string)
        default: break
        }
    }

    override func keyUp(with event: NSEvent) {
        if Int(event.keyCode) == kVK_Space { controller.moving = false }
    }

    override func rightMouseDown(with event: NSEvent) { controller.finish(nil) }

    override func draw(_ dirtyRect: NSRect) {
        if let still, let context = NSGraphicsContext.current?.cgContext {
            context.interpolationQuality = .none
            context.draw(still, in: bounds)
        }
        defer { drawLoupe() }
        let hole = (controller.pickWindow ? controller.hovered?.rect : controller.selection)
            .map { $0.offsetBy(dx: -screenFrame.minX, dy: -screenFrame.minY) }
        let scrim = NSBezierPath(rect: bounds)
        if let hole {
            scrim.append(NSBezierPath(roundedRect: hole, xRadius: 10, yRadius: 10))
            scrim.windingRule = .evenOdd
        }
        NSColor.black.withAlphaComponent(0.42).setFill()
        scrim.fill()

        guard let hole else {
            drawHint(controller.pickWindow ? String(localized: "Click a window to capture it · Esc to cancel")
                : String(localized: "Drag to select · Esc to cancel"))
            return
        }
        let edge = NSBezierPath(roundedRect: hole.insetBy(dx: -1, dy: -1), xRadius: 11, yRadius: 11)
        edge.lineWidth = 2
        NSColor.controlAccentColor.setStroke()
        edge.stroke()

        let label: String
        if controller.pickWindow {
            label = controller.hovered?.name ?? ""
        } else {
            let scale = window?.backingScaleFactor ?? 2
            label = "\(Int(hole.width * scale)) × \(Int(hole.height * scale))"
        }
        drawBadge(label, below: hole)
    }

    /// 120 pt square, 8x: 15 display pixels a side, gridded, centre pixel
    /// outlined, with `x, y` and `#RRGGBB` below. Bottom-right of the
    /// pointer, flipped at the display's edges. Not in window-pick.
    private func drawLoupe() {
        guard !controller.pickWindow, screenFrame.contains(controller.cursor),
              let still = controller.display(at: controller.cursor)
        else { return }
        let side: CGFloat = 120, cell: CGFloat = 8 // 8x: one display pixel per 8 pt
        let count = Int(side / cell)
        let (cx, cy) = still.local(controller.cursor)
        let point = CGPoint(x: controller.cursor.x - screenFrame.minX, y: controller.cursor.y - screenFrame.minY)
        let label = NSAttributedString(
            string: "\(cx), \(cy)  \(still.hex(x: cx, y: cy) ?? "")",
            attributes: [.font: NSFont.monospacedSystemFont(ofSize: 11, weight: .medium),
                         .foregroundColor: NSColor.white])
        // As the Windows overlay draws it: a square lens, and under it, 6 pt
        // down, its own pill sized to the text (wider than the lens is fine).
        // The pair flips at the display's edges and stays on screen whole.
        let text = label.size()
        let pill = CGSize(width: ceil(text.width) + 16, height: ceil(text.height) + 6)
        let gap: CGFloat = 20, spacing: CGFloat = 6
        let groupWidth = max(side, pill.width), groupHeight = side + spacing + pill.height
        var groupX = point.x + gap + side > bounds.maxX ? point.x - gap - side : point.x + gap
        groupX += (side - groupWidth) / 2 // the lens keeps its place; the pill centres under it
        groupX = min(max(groupX, bounds.minX + 2), bounds.maxX - 2 - groupWidth)
        var groupTop = point.y - gap // AppKit: y grows upward
        if groupTop - groupHeight < bounds.minY { groupTop = point.y + gap + groupHeight }
        groupTop = min(max(groupTop, bounds.minY + groupHeight + 2), bounds.maxY - 2)
        let lens = CGRect(x: groupX + (groupWidth - side) / 2, y: groupTop - side, width: side, height: side)
        let pillRect = CGRect(x: lens.midX - pill.width / 2, y: lens.minY - spacing - pill.height,
                              width: pill.width, height: pill.height)

        NSGraphicsContext.saveGraphicsState()
        NSBezierPath(rect: lens).addClip()
        let half = count / 2
        for row in 0..<count {
            for column in 0..<count {
                let x = cx - half + column, y = cy - half + row
                let rect = CGRect(x: lens.minX + CGFloat(column) * cell, y: lens.maxY - CGFloat(row + 1) * cell,
                                  width: cell, height: cell)
                if x >= 0, y >= 0, x < still.width, y < still.height {
                    let start = y * still.stride + x * 4
                    NSColor(srgbRed: CGFloat(still.bytes[start + 2]) / 255, green: CGFloat(still.bytes[start + 1]) / 255,
                            blue: CGFloat(still.bytes[start]) / 255, alpha: 1).setFill()
                } else {
                    NSColor.black.setFill()
                }
                rect.fill()
            }
        }
        let grid = NSBezierPath()
        for index in 0...count {
            let offset = CGFloat(index) * cell
            grid.move(to: CGPoint(x: lens.minX + offset, y: lens.minY))
            grid.line(to: CGPoint(x: lens.minX + offset, y: lens.maxY))
            grid.move(to: CGPoint(x: lens.minX, y: lens.minY + offset))
            grid.line(to: CGPoint(x: lens.maxX, y: lens.minY + offset))
        }
        grid.lineWidth = 1 / (window?.backingScaleFactor ?? 2)
        NSColor.white.withAlphaComponent(0.15).setStroke()
        grid.stroke()
        let centre = CGRect(x: lens.minX + CGFloat(half) * cell, y: lens.maxY - CGFloat(half + 1) * cell,
                            width: cell, height: cell)
        // Black outside, white inside: visible on any colour.
        NSColor.black.setStroke()
        NSBezierPath(rect: centre.insetBy(dx: -0.5, dy: -0.5)).stroke()
        NSColor.white.setStroke()
        NSBezierPath(rect: centre.insetBy(dx: 0.5, dy: 0.5)).stroke()
        NSGraphicsContext.restoreGraphicsState()
        // 1 px border round the lens, edge to edge with the pixels.
        let scale = window?.backingScaleFactor ?? 2
        let border = NSBezierPath(rect: lens.insetBy(dx: -0.5 / scale, dy: -0.5 / scale))
        border.lineWidth = 1 / scale
        NSColor.white.withAlphaComponent(0.6).setStroke()
        border.stroke()

        NSColor.black.withAlphaComponent(0.6).setFill()
        NSBezierPath(roundedRect: pillRect, xRadius: pill.height / 2, yRadius: pill.height / 2).fill()
        label.draw(at: CGPoint(x: pillRect.minX + 8, y: pillRect.minY + 3))
    }

    private func attributes() -> [NSAttributedString.Key: Any] {
        [.font: NSFont.systemFont(ofSize: 12, weight: .medium), .foregroundColor: NSColor.white]
    }

    private func drawBadge(_ text: String, below rect: CGRect) {
        let string = NSAttributedString(string: text, attributes: attributes())
        let size = string.size()
        var badge = CGRect(x: rect.midX - size.width / 2 - 10, y: rect.minY - size.height - 18,
                           width: size.width + 20, height: size.height + 8)
        if badge.minY < 8 { badge.origin.y = rect.minY + 10 }
        NSColor.black.withAlphaComponent(0.6).setFill()
        NSBezierPath(roundedRect: badge, xRadius: badge.height / 2, yRadius: badge.height / 2).fill()
        string.draw(at: CGPoint(x: badge.minX + 10, y: badge.minY + 4))
    }

    private func drawHint(_ text: String) {
        let mouse = NSEvent.mouseLocation
        guard screenFrame.contains(mouse) else { return }
        let string = NSAttributedString(string: text, attributes: attributes())
        let size = string.size()
        let badge = CGRect(x: bounds.midX - size.width / 2 - 14, y: bounds.maxY - 120,
                           width: size.width + 28, height: size.height + 14)
        NSColor.black.withAlphaComponent(0.6).setFill()
        NSBezierPath(roundedRect: badge, xRadius: badge.height / 2, yRadius: badge.height / 2).fill()
        string.draw(at: CGPoint(x: badge.minX + 14, y: badge.minY + 7))
    }
}
