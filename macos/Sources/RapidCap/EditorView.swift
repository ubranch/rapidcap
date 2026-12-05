// The annotation editor: one capture in its own fixed-size glass window.
// The canvas draws marks in SwiftUI for speed; Copy and Save go through the
// Rust core (`Core.render`), so the file is what the Windows editor writes.

import AppKit
import SwiftUI

struct EditorRoot: View {
    let model: AppModel
    let metrics: MetricsBox

    var body: some View {
        Group {
            if let url = model.editing, let source = model.editingSource, let image = NSImage(contentsOf: source) {
                EditorView(url: url, source: source, image: image, model: model, metrics: metrics).id(source)
            } else {
                Color.clear
            }
        }
        .ignoresSafeArea()
    }
}

private struct Draft: Equatable {
    var mark: Mark?
    var crop: CGRect?
}

struct EditorView: View {
    let url: URL
    /// The pixels as they were when the editor opened; every export reads these.
    let source: URL
    let image: NSImage
    let model: AppModel
    let metrics: MetricsBox

    @Local private var document: EditorDocument
    @Local private var tool: EditorTool = .arrow
    @Local private var color: RGB = RGB.swatches[0]
    @Local private var size: StrokeSize = .medium
    @Local private var draft = Draft()
    /// Where a drag started, in image pixels, and the mark it moves.
    @Local private var dragStart: CGPoint?
    @Local private var moving: (index: Int, original: Mark)?
    /// Set when Esc, Delete or Undo ends a drag, or it started off the
    /// picture: the rest of that gesture is ignored.
    @Local private var dragCancelled = false
    /// Text being typed, at its top-left in image pixels.
    @Local private var typing: (at: CGPoint, text: String)?
    @Local private var status: String?
    @Local private var busy = false
    @FocusState private var canvasFocused: Bool
    @FocusState private var textFocused: Bool
    @Environment(\.displayScale) private var displayScale

    init(url: URL, source: URL, image: NSImage, model: AppModel, metrics: MetricsBox) {
        self.url = url
        self.source = source
        self.image = image
        self.model = model
        self.metrics = metrics
        let pixels = image.representations.first.map { CGSize(width: $0.pixelsWide, height: $0.pixelsHigh) }
        _document = Local(wrappedValue: EditorDocument(imageSize: pixels ?? image.size))
    }

    var body: some View {
        VStack(spacing: 0) {
            titleRow
            GeometryReader { proxy in
                canvas(in: proxy.size)
            }
            .clipShape(.rect(cornerRadius: 12))
            .padding(.horizontal, 12)
            toolbar
            frameRow
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background { shortcuts }
        .onAppear { canvasFocused = true }
    }

    // MARK: title and toolbar

    private var titleRow: some View {
        HStack(spacing: 6) {
            Text(url.lastPathComponent)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer(minLength: 6)
            if let status {
                Text(status)
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .help(status)
            }
        }
        .padding(.leading, metrics.value.leading)
        .padding(.trailing, 10)
        .frame(height: metrics.value.centerFromTop * 2)
    }

    private var toolbar: some View {
        HStack(spacing: 6) {
            ForEach(EditorTool.allCases, id: \.self) { item in
                toolButton(item)
            }
            Divider().frame(height: 18)
            ForEach(RGB.swatches, id: \.self) { swatch in
                Button { pick(swatch) } label: {
                    Circle()
                        .fill(swatch.color)
                        .overlay(Circle().strokeBorder(.white.opacity(swatch == color ? 0.95 : 0.25),
                                                       lineWidth: swatch == color ? 2 : 1))
                        .frame(width: 16, height: 16)
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
            }
            Divider().frame(height: 18)
            ForEach(StrokeSize.allCases, id: \.self) { item in
                Button { setSize(item) } label: {
                    Text(item.label)
                        .font(.system(size: 10.5, weight: .bold))
                        .foregroundStyle(item == size ? .primary : .secondary)
                        .frame(width: 22, height: 22)
                        .contentShape(.circle)
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
                .glassEffect(item == size ? .regular.interactive() : .identity, in: .circle)
            }
            Spacer(minLength: 6)
            IconButton(symbol: "arrow.uturn.backward", help: String(localized: "Undo") + " (⌘Z)") { undo() }
            IconButton(symbol: "arrow.uturn.forward", help: String(localized: "Redo") + " (⇧⌘Z)") { redo() }
            IconButton(symbol: "doc.on.doc", help: String(localized: "Copy") + " (⌘C)") { copy() }
            IconButton(symbol: "square.and.arrow.down", help: String(localized: "Save") + " (⌘S)") { save() }
        }
        .padding(.horizontal, 12)
        .frame(height: 44)
        .disabled(busy)
    }

    private func toolButton(_ item: EditorTool) -> some View {
        Button { choose(item) } label: {
            Image(systemName: item.symbol)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(item == tool ? .primary : .secondary)
                .frame(width: 24, height: 24)
                .contentShape(.circle)
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .glassEffect(item == tool ? .regular.tint(.accentColor.opacity(0.5)).interactive() : .identity,
                     in: .circle)
        .help("\(item.name) (\(String(item.key).uppercased()))")
        .accessibilityLabel(item.name)
    }

    /// Backdrop, padding, corners and shadow, as the Windows editor's bottom
    /// row. With no backdrop the core draws no frame, so the rest dims.
    private var frameRow: some View {
        let framed = document.frame.framed
        return HStack(spacing: 8) {
            caption("Background")
            HStack(spacing: 4) {
                ForEach(EditorBackdrop.all, id: \.self) { backdrop in
                    backdropButton(backdrop)
                }
            }
            Group {
                caption("Padding")
                frameSlider(\.padding, max: EditorFrame.paddingMax)
                caption("Corners")
                frameSlider(\.radius, max: EditorFrame.radiusMax)
                Toggle(String(localized: "Shadow"), isOn: $document.frame.shadow)
                    .toggleStyle(.switch)
                    .controlSize(.mini)
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
            }
            .opacity(framed ? 1 : 0.4)
            .disabled(!framed)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 12)
        .frame(height: 32)
        .disabled(busy)
    }

    private func caption(_ key: String.LocalizationValue) -> some View {
        Text(String(localized: key))
            .font(.system(size: 11))
            .foregroundStyle(.secondary)
            .fixedSize()
    }

    private func backdropButton(_ backdrop: EditorBackdrop) -> some View {
        let selected = document.frame.backdrop == backdrop
        return Button { document.frame.backdrop = backdrop } label: {
            Group {
                switch backdrop {
                case .none:
                    Text(String(localized: "None"))
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(selected ? .primary : .secondary)
                        .padding(.horizontal, 6)
                        .frame(height: 18)
                case .gradient(let index):
                    let (from, to) = EditorBackdrop.gradients[index]
                    RoundedRectangle(cornerRadius: 5)
                        .fill(LinearGradient(colors: [from.color, to.color],
                                             startPoint: .topLeading, endPoint: .bottomTrailing))
                        .frame(width: 18, height: 18)
                case .solid:
                    RoundedRectangle(cornerRadius: 5)
                        .fill(EditorBackdrop.solidColor.color)
                        .frame(width: 18, height: 18)
                }
            }
            .overlay(RoundedRectangle(cornerRadius: 5)
                .strokeBorder(selected ? Color.accentColor : .white.opacity(0.25), lineWidth: selected ? 2 : 1))
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .help(backdropName(backdrop))
        .accessibilityLabel(backdropName(backdrop))
    }

    private func backdropName(_ backdrop: EditorBackdrop) -> String {
        switch backdrop {
        case .none: String(localized: "None")
        case .gradient(let index): String(localized: "Gradient \(index + 1)")
        case .solid: String(localized: "Solid")
        }
    }

    /// A 0...max whole-pixel slider and its value.
    private func frameSlider(_ key: WritableKeyPath<EditorFrame, Int>, max: Int) -> some View {
        HStack(spacing: 4) {
            Slider(value: Binding(get: { Double(document.frame[keyPath: key]) },
                                  set: { document.frame[keyPath: key] = Int($0.rounded()) }),
                   in: 0...Double(max))
                .controlSize(.mini)
                .frame(width: 90)
            Text("\(document.frame[keyPath: key])")
                .font(.system(size: 11).monospacedDigit())
                .foregroundStyle(.secondary)
                .frame(width: 26, alignment: .leading)
        }
    }

    /// Real but invisible buttons: a hidden button takes no keyboard shortcut.
    private var shortcuts: some View {
        ZStack {
            Button(String(localized: "Undo")) { undo() }.keyboardShortcut("z", modifiers: .command)
            Button(String(localized: "Redo")) { redo() }.keyboardShortcut("z", modifiers: [.command, .shift])
            Button(String(localized: "Copy")) { copy() }.keyboardShortcut("c", modifiers: .command)
            Button(String(localized: "Save")) { save() }.keyboardShortcut("s", modifiers: .command)
        }
        .opacity(0)
        .frame(width: 0, height: 0)
        .accessibilityHidden(true)
    }

    // MARK: canvas

    /// Image-to-view mapping: the picture fitted and centred, never shown
    /// larger than one image pixel per screen pixel. A frame's padding is
    /// part of what is fitted, so the preview shows the export's margins.
    private func fit(_ area: CGSize) -> (scale: Double, origin: CGPoint) {
        let pixels = document.imageSize
        guard pixels.width > 0, pixels.height > 0 else { return (1, .zero) }
        let bounds = CGRect(origin: .zero, size: pixels).union(document.framedRect)
        let scale = min(1 / max(1, displayScale), min(area.width / bounds.width, area.height / bounds.height))
        return (scale, CGPoint(x: (area.width - bounds.width * scale) / 2 - bounds.minX * scale,
                               y: (area.height - bounds.height * scale) / 2 - bounds.minY * scale))
    }

    private func canvas(in area: CGSize) -> some View {
        let (scale, origin) = fit(area)
        let toImage = { (p: CGPoint) in CGPoint(x: (p.x - origin.x) / scale, y: (p.y - origin.y) / scale) }
        let toView = { (p: CGPoint) in CGPoint(x: origin.x + p.x * scale, y: origin.y + p.y * scale) }
        let resolved = Image(nsImage: image)
        return ZStack(alignment: .topLeading) {
            Canvas { context, _ in
                let frame = CGRect(origin: origin, size: CGSize(width: document.imageSize.width * scale,
                                                                 height: document.imageSize.height * scale))
                drawFrame(in: &context, frame: frame, toView: toView, scale: scale)
                // Framed with a settled crop: the picture is what the export
                // keeps, the cropped part inside rounded corners, so the
                // backdrop shows round it. The crop tool still sees it all.
                let kept = document.frame.framed && draft.crop == nil && tool != .crop ? document.crop : nil
                let content = kept.map {
                    CGRect(origin: toView($0.origin), size: CGSize(width: $0.width * scale, height: $0.height * scale))
                } ?? frame
                let shape = document.frame.framed
                    ? Path(roundedRect: content, cornerRadius: Double(document.frame.effectiveRadius) * scale,
                           style: .circular)
                    : Path(frame)
                var plate = context
                plate.clip(to: shape)
                plate.draw(resolved, in: frame)
                var marks = document.marks
                if let mark = draft.mark { marks.append(mark) }
                let order = paintOrder(marks)
                var picture = context
                picture.clip(to: shape)
                for (step, index) in order.enumerated() {
                    let below = order[..<step].map { marks[$0] }
                    draw(marks[index], below: below, in: &picture, toView: toView, scale: scale,
                         image: resolved, frame: frame)
                }
                if let index = document.selected, document.marks.indices.contains(index) {
                    let box = document.marks[index].bounds
                    let rect = CGRect(origin: toView(box.origin),
                                      size: CGSize(width: box.width * scale, height: box.height * scale))
                    context.stroke(Path(rect.insetBy(dx: -3, dy: -3)), with: .color(.accentColor),
                                   style: StrokeStyle(lineWidth: 1, dash: [4, 3]))
                }
                if kept == nil, let crop = draft.crop ?? document.crop {
                    let rect = CGRect(origin: toView(crop.origin),
                                      size: CGSize(width: crop.width * scale, height: crop.height * scale))
                    var outside = Path(frame)
                    outside.addRect(rect)
                    context.fill(outside, with: .color(.black.opacity(0.55)), style: FillStyle(eoFill: true))
                    context.stroke(Path(rect), with: .color(.white),
                                   style: StrokeStyle(lineWidth: 1, dash: draft.crop == nil ? [] : [5, 4]))
                }
            }
            .contentShape(.rect)
            .gesture(DragGesture(minimumDistance: 0)
                .onChanged { dragged(from: toImage($0.startLocation), to: toImage($0.location), scale: scale) }
                .onEnded { ended(from: toImage($0.startLocation), to: toImage($0.location)) })
            // An export renders from the marks as they are now; edits wait.
            .allowsHitTesting(!busy)

            if let typing {
                TextField(String(localized: "Text"), text: Binding(
                    get: { typing.text },
                    set: { self.typing?.text = $0 }))
                    .textFieldStyle(.plain)
                    .font(.system(size: size.textSize * scale, weight: .semibold))
                    .foregroundStyle(color.color)
                    .frame(minWidth: 120, maxWidth: 360, alignment: .leading)
                    .fixedSize()
                    .offset(x: toView(typing.at).x, y: toView(typing.at).y)
                    .focused($textFocused)
                    .onSubmit { finishText() }
                    .onExitCommand { finishText() }
            }
        }
        .focusable()
        .focusEffectDisabled()
        .focused($canvasFocused)
        .onKeyPress(phases: .down) { press in key(press) }
    }

    /// The backdrop and shadow the core will frame the export with, under
    /// the picture. `frame` is the whole image in view points.
    private func drawFrame(in context: inout GraphicsContext, frame: CGRect,
                           toView: (CGPoint) -> CGPoint, scale: Double) {
        let settings = document.frame
        guard settings.framed else { return }
        let outer = document.framedRect
        let rect = CGRect(origin: toView(outer.origin),
                          size: CGSize(width: outer.width * scale, height: outer.height * scale))
        switch settings.backdrop {
        case .none:
            return
        case .gradient(let index):
            let (from, to) = EditorBackdrop.gradients[index % EditorBackdrop.gradients.count]
            context.fill(Path(rect), with: .linearGradient(Gradient(colors: [from.color, to.color]),
                                                           startPoint: rect.origin,
                                                           endPoint: CGPoint(x: rect.maxX, y: rect.maxY)))
        case .solid:
            context.fill(Path(rect), with: .color(EditorBackdrop.solidColor.color))
        }
        let pad = Double(settings.effectivePadding)
        guard settings.shadow, pad > 0 else { return }
        // As the core draws it: the shape moved down pad/6, blurred by about pad/4, 35% black.
        let content = document.crop.map {
            CGRect(origin: toView($0.origin), size: CGSize(width: $0.width * scale, height: $0.height * scale))
        } ?? frame
        let corner = Double(settings.effectiveRadius) * scale
        context.drawLayer { layer in
            layer.addFilter(.shadow(color: .black.opacity(0.35), radius: max(1, (pad / 4).rounded(.down)) * scale,
                                    x: 0, y: (pad / 6).rounded() * scale))
            layer.fill(Path(roundedRect: content, cornerRadius: corner, style: .circular), with: .color(.black))
        }
    }

    /// The core's draw order: Spotlight dims first, under every other mark;
    /// the rest in the order they were made.
    private func paintOrder(_ marks: [Mark]) -> [Int] {
        marks.indices.filter { marks[$0].kind == .spotlight } + marks.indices.filter { marks[$0].kind != .spotlight }
    }

    /// `below` is what the core has drawn before `mark`: a blur covers it too.
    private func draw(_ mark: Mark, below: [Mark], in context: inout GraphicsContext,
                      toView: (CGPoint) -> CGPoint, scale: Double, image: Image, frame: CGRect) {
        let points = mark.points.map(toView)
        let shading = GraphicsContext.Shading.color(mark.color.color)
        let stroke = StrokeStyle(lineWidth: max(1, mark.width * scale), lineCap: .round, lineJoin: .round)
        func span() -> CGRect { points.count > 1 ? spanned(points[0], points[1]) : .zero }
        switch mark.kind {
        case .pen, .highlighter:
            var path = Path()
            path.addLines(points)
            if points.count == 1 { path.addLine(to: points[0]) }
            if mark.kind == .highlighter {
                // Multiplied, as the core renders it: white leaves the picture as it is.
                context.drawLayer { layer in
                    layer.blendMode = .multiply
                    layer.stroke(path, with: shading, style: stroke)
                }
            } else {
                context.stroke(path, with: shading, style: stroke)
            }
        case .line, .arrow:
            guard points.count > 1 else { return }
            let (from, to) = (points[0], points[1])
            var path = Path()
            path.move(to: from)
            path.addLine(to: to)
            context.stroke(path, with: shading, style: stroke)
            if mark.kind == .arrow {
                let angle = atan2(to.y - from.y, to.x - from.x)
                let head = max(8, mark.width * scale * 4)
                var tip = Path()
                tip.move(to: to)
                tip.addLine(to: CGPoint(x: to.x - head * cos(angle - 0.45), y: to.y - head * sin(angle - 0.45)))
                tip.addLine(to: CGPoint(x: to.x - head * cos(angle + 0.45), y: to.y - head * sin(angle + 0.45)))
                tip.closeSubpath()
                context.fill(tip, with: shading)
            }
        case .rect:
            context.stroke(Path(span()), with: shading, style: stroke)
        case .ellipse:
            context.stroke(Path(ellipseIn: span()), with: shading, style: stroke)
        case .pixelate:
            context.drawLayer { layer in
                layer.clip(to: Path(span()))
                layer.addFilter(.blur(radius: 8 * scale))
                layer.draw(image, in: frame)
                for (index, under) in below.enumerated() {
                    draw(under, below: Array(below[..<index]), in: &layer, toView: toView, scale: scale,
                         image: image, frame: frame)
                }
            }
        case .spotlight:
            var outside = Path(frame)
            outside.addRect(span())
            context.fill(outside, with: .color(.black.opacity(0.5)), style: FillStyle(eoFill: true))
        case .text:
            guard let at = points.first else { return }
            context.draw(Text(mark.text).font(.system(size: mark.width * scale, weight: .semibold))
                .foregroundStyle(mark.color.color), at: at, anchor: .topLeading)
        case .step:
            guard let at = points.first else { return }
            let d = mark.width * scale
            context.fill(Path(ellipseIn: CGRect(x: at.x - d / 2, y: at.y - d / 2, width: d, height: d)),
                         with: shading)
            context.draw(Text("\(mark.n)").font(.system(size: d * 0.55, weight: .bold)).foregroundStyle(.white),
                         at: at, anchor: .center)
        }
    }

    // MARK: input

    private func dragged(from start: CGPoint, to point: CGPoint, scale: Double) {
        canvasFocused = typing == nil
        if dragStart == nil {
            dragStart = start
            // Only the picture takes marks, and only its visible part selects.
            let visible = document.crop ?? CGRect(origin: .zero, size: document.imageSize)
            dragCancelled = !visible.contains(start)
            if tool == .select, !dragCancelled {
                document.selected = document.hit(start, slop: 6 / scale)
                if let index = document.selected { moving = (index, document.marks[index]) }
            }
        }
        guard !dragCancelled else { return }
        switch tool {
        case .select:
            guard let moving, document.marks.indices.contains(moving.index) else { return }
            if document.marks[moving.index] == moving.original, point != start { document.beginChange() }
            document.replace(moving.index, with: moving.original.translated(
                by: CGSize(width: point.x - start.x, height: point.y - start.y)))
        case .pen, .highlighter:
            if draft.mark == nil {
                draft.mark = newMark(tool == .pen ? .pen : .highlighter, [start])
            }
            draft.mark?.points.append(point)
        case .arrow, .line, .rect, .ellipse, .pixelate, .spotlight:
            let kind: Mark.Kind = switch tool {
            case .arrow: .arrow
            case .line: .line
            case .rect: .rect
            case .ellipse: .ellipse
            case .pixelate: .pixelate
            default: .spotlight
            }
            draft.mark = newMark(kind, [start, point])
        case .crop:
            draft.crop = spanned(start, point)
        case .text, .step:
            break
        }
    }

    private func ended(from start: CGPoint, to point: CGPoint) {
        defer {
            dragStart = nil
            moving = nil
            dragCancelled = false
        }
        guard !dragCancelled else { return }
        switch tool {
        case .select:
            return
        case .text:
            finishText()
            typing = (start, "")
            textFocused = true
        case .step:
            var mark = newMark(.step, [start])
            mark.n = document.nextStep
            document.add(mark)
        case .crop:
            // Waits for Enter (apply) or Esc (cancel).
            if let crop = draft.crop, crop.width < 2 || crop.height < 2 { draft.crop = nil }
        default:
            guard var mark = draft.mark else { return }
            draft.mark = nil
            if mark.kind == .pen || mark.kind == .highlighter || hypot(point.x - start.x, point.y - start.y) >= 2 {
                if mark.kind == .pen || mark.kind == .highlighter, mark.points.count == 1 { mark.points.append(point) }
                document.add(mark)
            }
        }
    }

    private func newMark(_ kind: Mark.Kind, _ points: [CGPoint]) -> Mark {
        let width = switch kind {
        case .text: size.textSize
        case .step: size.stepSize
        case .highlighter: size.width * highlightFactor
        default: size.width
        }
        return Mark(kind: kind, points: points, color: color, width: width)
    }

    private func finishText() {
        guard let typing else { return }
        self.typing = nil
        canvasFocused = true
        let text = typing.text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        var mark = newMark(.text, [typing.at])
        mark.text = text
        document.add(mark)
    }

    /// End the drag in progress: a moved mark goes back, a drawn one is dropped.
    private func cancelDrag() {
        guard dragStart != nil, !dragCancelled else { return }
        if let moving, document.marks.indices.contains(moving.index),
           document.marks[moving.index] != moving.original {
            document.revert()
        }
        moving = nil
        draft.mark = nil
        if tool == .crop { draft.crop = nil }
        dragCancelled = true
    }

    private func key(_ press: KeyPress) -> KeyPress.Result {
        guard !busy, typing == nil, press.modifiers.isDisjoint(with: [.command, .control, .option]) else { return .ignored }
        switch press.key {
        case .return where draft.crop != nil:
            document.setCrop(draft.crop)
            draft.crop = nil
        case .escape:
            if dragStart != nil, !dragCancelled { cancelDrag() } else if draft.crop != nil { draft.crop = nil } else if document.selected != nil { document.selected = nil } else {
                model.closeEditor()
            }
        case .delete, .deleteForward:
            cancelDrag()
            document.deleteSelected()
        default:
            guard let letter = press.characters.first, let next = EditorTool.from(key: letter) else { return .ignored }
            choose(next)
        }
        return .handled
    }

    private func choose(_ next: EditorTool) {
        finishText()
        if next != .crop { draft.crop = nil }
        if next != .select { document.selected = nil }
        tool = next
        canvasFocused = true
    }

    /// A colour or size applies to the selected mark too, as one undo step.
    private func pick(_ swatch: RGB) {
        color = swatch
        restyle { $0.color = swatch }
    }

    private func setSize(_ next: StrokeSize) {
        size = next
        restyle { mark in
            mark.width = switch mark.kind {
            case .text: next.textSize
            case .step: next.stepSize
            case .highlighter: next.width * highlightFactor
            default: next.width
            }
        }
    }

    private func restyle(_ change: (inout Mark) -> Void) {
        guard let index = document.selected, document.marks.indices.contains(index) else { return }
        var mark = document.marks[index]
        change(&mark)
        guard mark != document.marks[index] else { return }
        let keep = document.selected
        document.beginChange()
        document.replace(index, with: mark)
        document.selected = keep
    }

    private func undo() {
        guard !busy else { return }
        cancelDrag()
        finishText()
        document.undo()
    }

    private func redo() {
        guard !busy else { return }
        cancelDrag()
        document.redo()
    }

    // MARK: output

    /// Off the main thread: a large capture takes a moment to render. Typed
    /// text is committed first so it is in the export, and Quit waits for
    /// the file to be written.
    private func run(_ work: @escaping @Sendable (EditorDocument) throws -> URL,
                     then: @escaping @MainActor (URL) throws -> String) {
        guard !busy else { return }
        cancelDrag()
        finishText()
        let missing = Core.missingGlyphs(document.texts())
        guard missing.isEmpty else {
            status = String(localized: "The saved picture cannot show: \(missing)")
            return
        }
        let snapshot = document
        busy = true
        model.beginWork()
        Task {
            let result = await Task.detached { Result { try work(snapshot) } }.value
            busy = false
            model.endWork()
            do {
                status = try then(try result.get())
            } catch {
                status = String(localized: "Failed: \(error.localizedDescription)")
            }
        }
    }

    private func copy() {
        let source = source
        run({ try Core.renderPreview(source, document: $0) }) { rendered in
            try copyCapture(rendered)
            return String(localized: "Copied")
        }
    }

    /// Renders from the untouched copy taken when the editor opened, so
    /// saving over the open file never draws the marks twice.
    private func save() {
        let (source, url) = (source, url)
        run({ try Core.render(source, document: $0, to: try Core.editedPath(url)) }) { [model] saved in
            model.capturesVersion += 1
            return String(localized: "Saved \(saved.lastPathComponent)")
        }
    }
}

extension RGB {
    var color: Color { Color(red: Double(r) / 255, green: Double(g) / 255, blue: Double(b) / 255) }
}
