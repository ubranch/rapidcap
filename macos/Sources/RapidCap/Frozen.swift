// The still of each display the selection overlay shows. The loupe reads its
// colour from these bytes and the core cuts the screenshot from the same
// bytes, so the hex the user copies is the pixel that gets saved.

import AppKit
import ScreenCaptureKit

struct FrozenDisplay: @unchecked Sendable {
    let displayID: CGDirectDisplayID
    /// AppKit global points, bottom-left origin.
    let frame: CGRect
    let scale: CGFloat
    let image: CGImage
    /// Top-down BGRA rows, premultiplied, opaque.
    let bytes: [UInt8]
    let stride: Int
    let width: Int
    let height: Int

    /// Where the still sits in the core's space: global Core Graphics device
    /// pixels at the main display's scale, the space `Pick.pixels` uses.
    var pixels: PixelRect {
        let primary = NSScreen.screens.first
        let primaryScale = primary?.backingScaleFactor ?? 2
        let top = (primary?.frame.maxY ?? 0) - frame.maxY
        return PixelRect(x: Int32((frame.minX * primaryScale).rounded()), y: Int32((top * primaryScale).rounded()),
                         width: UInt32(width), height: UInt32(height))
    }

    /// `points` in this display's own pixels, each edge rounded to a pixel.
    /// Nil unless the rect lies wholly on this display: a still of one
    /// display cannot supply the rest of a window that spans two.
    func localPixels(_ points: CGRect) -> PixelRect? {
        guard frame.insetBy(dx: -0.01, dy: -0.01).contains(points) else { return nil }
        let left = ((points.minX - frame.minX) * scale).rounded()
        let top = ((frame.maxY - points.maxY) * scale).rounded()
        let right = ((points.maxX - frame.minX) * scale).rounded()
        let bottom = ((frame.maxY - points.minY) * scale).rounded()
        let rect = PixelRect(x: Int32(max(0, left)), y: Int32(max(0, top)),
                             width: UInt32(max(0, min(right, CGFloat(width)) - max(0, left))),
                             height: UInt32(max(0, min(bottom, CGFloat(height)) - max(0, top))))
        return rect.width > 0 && rect.height > 0 ? rect : nil
    }

    /// A rect in this display's pixels as the core's pixels, cut from this
    /// still: its origin plus the local offset, at the display's own scale.
    func corePixels(_ local: PixelRect) -> PixelRect {
        let origin = pixels
        return PixelRect(x: origin.x + local.x, y: origin.y + local.y, width: local.width, height: local.height)
    }

    /// A rect in this display's pixels as AppKit global points.
    func points(_ local: PixelRect) -> CGRect {
        CGRect(x: frame.minX + CGFloat(local.x) / scale,
               y: frame.maxY - CGFloat(Int(local.y) + Int(local.height)) / scale,
               width: CGFloat(local.width) / scale, height: CGFloat(local.height) / scale)
    }

    /// Makes this still the source of the next screenshot and returns the
    /// pick that cuts `local` out of it, in its own pixels.
    /// `local` as a picture of its own. Not `CGImage.cropping` alone: that
    /// keeps the whole display's bytes alive for as long as the cut lives.
    func cut(_ local: PixelRect) -> CGImage? {
        guard let crop = image.cropping(to: CGRect(x: Int(local.x), y: Int(local.y),
                                                   width: Int(local.width), height: Int(local.height))),
              let space = crop.colorSpace ?? CGColorSpace(name: CGColorSpace.sRGB),
              let context = CGContext(data: nil, width: crop.width, height: crop.height, bitsPerComponent: 8,
                                      bytesPerRow: 0, space: space,
                                      bitmapInfo: CGBitmapInfo.byteOrder32Little.rawValue
                                          | CGImageAlphaInfo.premultipliedFirst.rawValue)
        else { return nil }
        context.draw(crop, in: CGRect(x: 0, y: 0, width: crop.width, height: crop.height))
        return context.makeImage()
    }

    /// The pick for `local` without handing the still to the core: what
    /// Copy text and Pin use, and what a delayed shot remembers.
    func pick(_ local: PixelRect, processName: String?, withImage: Bool) -> Pick {
        Pick(points: points(local), processName: processName, display: displayID, local: local,
             image: withImage ? cut(local) : nil)
    }

    func hold(_ local: PixelRect, processName: String?) -> Pick {
        Core.holdFrozen(self)
        return Pick(points: points(local), processName: processName, exact: corePixels(local),
                    display: displayID, local: local)
    }

    /// Display-local pixel under a global AppKit point.
    func local(_ point: CGPoint) -> (x: Int, y: Int) {
        (Int(((point.x - frame.minX) * scale).rounded(.down)),
         Int(((frame.maxY - point.y) * scale).rounded(.down)))
    }

    func hex(x: Int, y: Int) -> String? { sampleHex(bytes, stride: stride, width: width, height: height, x: x, y: y) }

    static func grab(_ screens: [NSScreen]) async -> [CGDirectDisplayID: FrozenDisplay] {
        guard let content = try? await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        else { return [:] }
        // RapidCap's own windows - the panel left up, the preview - stay out
        // of the still, as they stay out of recordings.
        let ownPid = ProcessInfo.processInfo.processIdentifier
        let own = content.applications.filter { $0.processID == ownPid }
        var result: [CGDirectDisplayID: FrozenDisplay] = [:]
        for screen in screens {
            guard let id = screen.displayID,
                  let display = content.displays.first(where: { $0.displayID == id })
            else { continue }
            let scale = screen.backingScaleFactor
            let config = SCStreamConfiguration()
            config.width = Int((screen.frame.width * scale).rounded())
            config.height = Int((screen.frame.height * scale).rounded())
            config.showsCursor = false
            config.pixelFormat = kCVPixelFormatType_32BGRA
            config.captureResolution = .best
            let filter = SCContentFilter(display: display, excludingApplications: own, exceptingWindows: [])
            guard let image = try? await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config),
                  let frozen = FrozenDisplay(id: id, frame: screen.frame, scale: scale, image: image)
            else { continue }
            result[id] = frozen
        }
        return result
    }

    private init?(id: CGDirectDisplayID, frame: CGRect, scale: CGFloat, image: CGImage) {
        let width = image.width, height = image.height, stride = width * 4
        var bytes = [UInt8](repeating: 0, count: stride * height)
        // The image's own colour space: no conversion, so these are the
        // values the display was showing.
        let space = image.colorSpace ?? CGColorSpace(name: CGColorSpace.sRGB)!
        let info = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
        let drawn = bytes.withUnsafeMutableBytes { raw -> Bool in
            guard let context = CGContext(data: raw.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: stride, space: space, bitmapInfo: info)
            else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        guard drawn else { return nil }
        self.displayID = id
        self.frame = frame
        self.scale = scale
        self.image = image
        self.bytes = bytes
        self.stride = stride
        self.width = width
        self.height = height
    }
}

/// `#RRGGBB` of one pixel in top-down BGRA rows: the byte order the core
/// turns into the saved PNG's RGB. Nil off the picture.
func sampleHex(_ bytes: [UInt8], stride: Int, width: Int, height: Int, x: Int, y: Int) -> String? {
    guard x >= 0, y >= 0, x < width, y < height else { return nil }
    let start = y * stride + x * 4
    guard start + 3 < bytes.count else { return nil }
    return String(format: "#%02X%02X%02X", bytes[start + 2], bytes[start + 1], bytes[start])
}

extension NSScreen {
    var displayID: CGDirectDisplayID? {
        (deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value
    }
}

extension FrozenDisplay {
    /// `points` as the screen shows them now, cut from a fresh still: the
    /// source of a delayed Copy text or Pin. RapidCap's own windows stay out,
    /// as they do of every still. Also the display's scale, so a pin shows
    /// the pixels at 1:1.
    @MainActor
    static func live(_ points: CGRect) async -> (image: CGImage, scale: CGFloat)? {
        let centre = CGPoint(x: points.midX, y: points.midY)
        guard let screen = NSScreen.screens.first(where: { $0.frame.contains(centre) }),
              let id = screen.displayID,
              let still = await grab([screen])[id],
              let local = still.localPixels(points),
              let cut = still.cut(local)
        else { return nil }
        return (cut, still.scale)
    }
}
