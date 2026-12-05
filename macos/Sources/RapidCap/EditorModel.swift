// The editor's document: the marks drawn over one capture, undo/redo and
// selection. Pure logic, no drawing; EditorView draws it and the Rust core
// renders the file from the same marks (`Core.render`), so Copy and Save
// match what Windows writes.
//
// The JSON is `rapidcap_capture::Annotation` and `Beautify` through serde:
// `{"kind": "<snake_case>", ...}`, points `{"x","y"}` in source pixels,
// colours `[r,g,b]`.

import CoreGraphics
import Foundation

enum EditorTool: String, CaseIterable {
    case select, pen, arrow, line, rect, ellipse, text, pixelate, highlighter, step, spotlight, crop

    /// The same letters as the Windows editor.
    var key: Character {
        switch self {
        case .select: "v"
        case .pen: "p"
        case .arrow: "a"
        case .line: "l"
        case .rect: "r"
        case .ellipse: "e"
        case .text: "t"
        case .pixelate: "b"
        case .highlighter: "h"
        case .step: "n"
        case .spotlight: "s"
        case .crop: "c"
        }
    }

    static func from(key: Character) -> EditorTool? {
        allCases.first { $0.key == Character(key.lowercased()) }
    }

    var symbol: String {
        switch self {
        case .select: "cursorarrow"
        case .pen: "scribble"
        case .arrow: "arrow.up.right"
        case .line: "line.diagonal"
        case .rect: "rectangle"
        case .ellipse: "circle"
        case .text: "textformat"
        case .pixelate: "mosaic"
        case .highlighter: "highlighter"
        case .step: "1.circle.fill"
        case .spotlight: "light.max"
        case .crop: "crop"
        }
    }

    var name: String {
        switch self {
        case .select: String(localized: "Select")
        case .pen: String(localized: "Pen")
        case .arrow: String(localized: "Arrow")
        case .line: String(localized: "Line")
        case .rect: String(localized: "Rectangle")
        case .ellipse: String(localized: "Ellipse")
        case .text: String(localized: "Text")
        case .pixelate: String(localized: "Blur")
        case .highlighter: String(localized: "Highlighter")
        case .step: String(localized: "Step")
        case .spotlight: String(localized: "Spotlight")
        case .crop: String(localized: "Crop")
        }
    }
}

/// An 8-bit RGB colour, `[r,g,b]` in JSON.
struct RGB: Equatable, Hashable {
    var r: UInt8, g: UInt8, b: UInt8

    /// The Windows editor's six swatches.
    static let swatches: [RGB] = [
        RGB(r: 0xef, g: 0x44, b: 0x44), RGB(r: 0xfa, g: 0xcc, b: 0x15), RGB(r: 0x22, g: 0xc5, b: 0x5e),
        RGB(r: 0x3b, g: 0x82, b: 0xf6), RGB(r: 0x11, g: 0x11, b: 0x11), RGB(r: 0xff, g: 0xff, b: 0xff),
    ]
}

/// Stroke widths in image pixels (S/M/L), and the text and step sizes each picks.
enum StrokeSize: Int, CaseIterable {
    case small, medium, large

    var width: Double { [2, 4, 8][rawValue] }
    var textSize: Double { [18, 28, 44][rawValue] }
    var stepSize: Double { [28, 40, 56][rawValue] }
    var label: String { ["S", "M", "L"][rawValue] }
}

/// Highlighter width as a multiple of the stroke, as on Windows.
let highlightFactor = 4.0

/// One annotation in source-image pixels. `points` holds every point for
/// pen and highlighter, `[a, b]` or `[from, to]` for two-point marks and
/// `[at]` for text and step. `width` is the stroke, or the size for text and step.
struct Mark: Equatable {
    enum Kind: String {
        case pen, highlighter, arrow, line, rect, ellipse, text, pixelate, step, spotlight
    }

    var kind: Kind
    var points: [CGPoint]
    var color = RGB.swatches[0]
    var width = 4.0
    var text = ""
    var n = 0

    /// Axis-aligned bounds, padded by the stroke. Text is estimated: the
    /// exact extent is the core's font, which the canvas does not load.
    var bounds: CGRect {
        let xs = points.map(\.x), ys = points.map(\.y)
        var box = CGRect(x: xs.min() ?? 0, y: ys.min() ?? 0, width: 0, height: 0)
        box.size = CGSize(width: (xs.max() ?? 0) - box.minX, height: (ys.max() ?? 0) - box.minY)
        switch kind {
        case .text:
            let lines = text.split(separator: "\n", omittingEmptySubsequences: false)
            let longest = lines.map(\.count).max() ?? 0
            return CGRect(x: box.minX, y: box.minY, width: Double(longest) * width * 0.6,
                          height: Double(lines.count) * width * 1.25)
        case .step:
            return box.insetBy(dx: -width / 2, dy: -width / 2)
        case .arrow:
            return box.insetBy(dx: -width * 2.5, dy: -width * 2.5)
        case .pixelate, .spotlight:
            return box
        default:
            return box.insetBy(dx: -width / 2, dy: -width / 2)
        }
    }

    func translated(by delta: CGSize) -> Mark {
        var moved = self
        moved.points = points.map { CGPoint(x: $0.x + delta.width, y: $0.y + delta.height) }
        return moved
    }
}

extension Mark: Encodable {
    private struct Key: CodingKey {
        var stringValue: String
        var intValue: Int? { nil }
        init(_ name: String) { stringValue = name }
        init?(stringValue: String) { self.stringValue = stringValue }
        init?(intValue: Int) { nil }
    }

    func encode(to encoder: Encoder) throws {
        var out = encoder.container(keyedBy: Key.self)
        func point(_ name: String, _ index: Int) throws {
            let p = points.indices.contains(index) ? points[index] : .zero
            try out.encode(["x": p.x, "y": p.y], forKey: Key(name))
        }
        try out.encode(kind.rawValue, forKey: Key("kind"))
        let color = [color.r, color.g, color.b]
        switch kind {
        case .pen, .highlighter:
            try out.encode(points.map { ["x": $0.x, "y": $0.y] }, forKey: Key("points"))
            try out.encode(color, forKey: Key("color"))
            try out.encode(width, forKey: Key("width"))
        case .arrow, .line:
            try point("from", 0)
            try point("to", 1)
            try out.encode(color, forKey: Key("color"))
            try out.encode(width, forKey: Key("width"))
        case .rect, .ellipse:
            try point("a", 0)
            try point("b", 1)
            try out.encode(color, forKey: Key("color"))
            try out.encode(width, forKey: Key("width"))
        case .pixelate, .spotlight:
            try point("a", 0)
            try point("b", 1)
        case .text:
            try point("at", 0)
            try out.encode(text, forKey: Key("text"))
            try out.encode(color, forKey: Key("color"))
            try out.encode(width, forKey: Key("size"))
        case .step:
            try point("at", 0)
            try out.encode(n, forKey: Key("n"))
            try out.encode(color, forKey: Key("color"))
            try out.encode(width, forKey: Key("size"))
        }
    }
}

/// The backdrop behind a framed picture: `rapidcap_capture::Backdrop`.
enum EditorBackdrop: Hashable {
    case none
    /// Index into `EditorBackdrop.gradients`.
    case gradient(Int)
    case solid

    /// Top-left to bottom-right stops: the core's `GRADIENTS`, in the same order.
    static let gradients: [(RGB, RGB)] = [
        (RGB(r: 0x4f, g: 0x46, b: 0xe5), RGB(r: 0xdb, g: 0x27, b: 0x77)),
        (RGB(r: 0x0e, g: 0xa5, b: 0xe9), RGB(r: 0x25, g: 0x63, b: 0xeb)),
        (RGB(r: 0x10, g: 0xb9, b: 0x81), RGB(r: 0x0d, g: 0x94, b: 0x88)),
        (RGB(r: 0xf5, g: 0x9e, b: 0x0b), RGB(r: 0xef, g: 0x44, b: 0x44)),
    ]
    /// The core's `SOLID`.
    static let solidColor = RGB(r: 0xe5, g: 0xe7, b: 0xeb)
    static let all: [EditorBackdrop] = [.none] + gradients.indices.map { .gradient($0) } + [.solid]
}

/// The frame settings of `rapidcap_capture::Beautify`, with the Windows
/// editor's defaults and limits.
struct EditorFrame: Equatable {
    static let paddingMax = 128
    static let radiusMax = 32

    var backdrop: EditorBackdrop = .none
    var padding = 48
    var radius = 12
    var shadow = true

    var framed: Bool { backdrop != .none }
    /// As the core applies it: no backdrop, no frame.
    var effectivePadding: Int { framed ? min(max(padding, 0), Self.paddingMax) : 0 }
    var effectiveRadius: Int { min(max(radius, 0), Self.radiusMax) }
}

/// `rapidcap_capture::Beautify`: the frame plus the crop.
struct EditorBeautify: Encodable {
    var frame = EditorFrame()
    var crop: CGRect?

    private enum CodingKeys: String, CodingKey { case backdrop, padding, radius, shadow, crop }
    private struct Kind: Encodable {
        let kind: String
        var index: Int?
    }

    func encode(to encoder: Encoder) throws {
        var out = encoder.container(keyedBy: CodingKeys.self)
        switch frame.backdrop {
        case .none: try out.encode(Kind(kind: "none"), forKey: .backdrop)
        case .gradient(let index): try out.encode(Kind(kind: "gradient", index: index), forKey: .backdrop)
        case .solid: try out.encode(Kind(kind: "solid"), forKey: .backdrop)
        }
        try out.encode(min(max(frame.padding, 0), EditorFrame.paddingMax), forKey: .padding)
        try out.encode(frame.effectiveRadius, forKey: .radius)
        try out.encode(frame.shadow, forKey: .shadow)
        if let crop {
            try out.encode([["x": crop.minX, "y": crop.minY], ["x": crop.maxX, "y": crop.maxY]], forKey: .crop)
        } else {
            try out.encodeNil(forKey: .crop)
        }
    }
}

/// Marks, crop and history for one capture.
struct EditorDocument: Equatable {
    private struct State: Equatable {
        var marks: [Mark]
        var crop: CGRect?
    }

    let imageSize: CGSize
    private(set) var marks: [Mark] = []
    private(set) var crop: CGRect?
    /// Backdrop, padding, corners and shadow. Not in the undo history, as on Windows.
    var frame = EditorFrame()
    var selected: Int?
    private var undoStack: [State] = []
    private var redoStack: [State] = []

    init(imageSize: CGSize) { self.imageSize = imageSize }

    var canUndo: Bool { !undoStack.isEmpty }
    var canRedo: Bool { !redoStack.isEmpty }
    var isEmpty: Bool { marks.isEmpty && crop == nil }

    /// Step numbers continue from the highest one on the picture.
    var nextStep: Int { (marks.filter { $0.kind == .step }.map(\.n).max() ?? 0) + 1 }

    private mutating func record() {
        undoStack.append(State(marks: marks, crop: crop))
        redoStack.removeAll()
    }

    mutating func add(_ mark: Mark) {
        record()
        marks.append(mark)
        selected = marks.count - 1
    }

    /// Replace a mark without a history entry; `beginChange` took one first.
    mutating func replace(_ index: Int, with mark: Mark) {
        guard marks.indices.contains(index) else { return }
        marks[index] = mark
    }

    /// One undo entry for a change made of many `replace` calls (a drag).
    mutating func beginChange() { record() }

    /// Undo the open change (a drag) without leaving a redo step.
    mutating func revert() {
        guard let last = undoStack.popLast() else { return }
        (marks, crop) = (last.marks, last.crop)
    }

    /// Every text mark's characters the render font cannot draw.
    func texts() -> String { marks.filter { $0.kind == .text }.map(\.text).joined() }

    mutating func deleteSelected() {
        guard let index = selected, marks.indices.contains(index) else { return }
        record()
        marks.remove(at: index)
        selected = nil
    }

    /// Clamped to the picture; an empty rect removes the crop.
    mutating func setCrop(_ rect: CGRect?) {
        let clamped = rect.map { $0.standardized.intersection(CGRect(origin: .zero, size: imageSize)) }
        let next = clamped.flatMap { $0.isNull || $0.width < 1 || $0.height < 1 ? nil : $0.integral }
        guard next != crop else { return }
        record()
        crop = next
    }

    mutating func undo() {
        guard let last = undoStack.popLast() else { return }
        redoStack.append(State(marks: marks, crop: crop))
        (marks, crop, selected) = (last.marks, last.crop, nil)
    }

    mutating func redo() {
        guard let next = redoStack.popLast() else { return }
        undoStack.append(State(marks: marks, crop: crop))
        (marks, crop, selected) = (next.marks, next.crop, nil)
    }

    /// The topmost mark under `point`, with `slop` pixels of tolerance.
    func hit(_ point: CGPoint, slop: Double) -> Int? {
        marks.indices.last { marks[$0].bounds.insetBy(dx: -slop, dy: -slop).contains(point) }
    }

    func annotationsJSON() throws -> String {
        String(decoding: try JSONEncoder().encode(marks), as: UTF8.self)
    }

    func beautifyJSON() throws -> String {
        String(decoding: try JSONEncoder().encode(EditorBeautify(frame: frame, crop: crop)), as: UTF8.self)
    }

    /// The picture as exported, in image pixels: the crop (or the whole
    /// image) and, when framed, the padding around it.
    var framedRect: CGRect {
        let content = crop ?? CGRect(origin: .zero, size: imageSize)
        let pad = Double(frame.effectivePadding)
        return content.insetBy(dx: -pad, dy: -pad)
    }
}

/// Two points as the rect they span.
func spanned(_ a: CGPoint, _ b: CGPoint) -> CGRect {
    CGRect(x: min(a.x, b.x), y: min(a.y, b.y), width: abs(a.x - b.x), height: abs(a.y - b.y))
}
