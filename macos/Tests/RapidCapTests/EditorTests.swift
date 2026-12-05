// Editor document logic and the JSON it hands the Rust core.

import CoreGraphics
import Foundation
import Testing
@testable import RapidCap

private func json(_ text: String) -> NSObject {
    (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? NSObject ?? NSNull()
}

@Test func marksEncodeAsTheSharedAnnotationJSON() throws {
    var doc = EditorDocument(imageSize: CGSize(width: 300, height: 200))
    doc.add(Mark(kind: .line, points: [CGPoint(x: 10, y: 20), CGPoint(x: 120, y: 20)],
                 color: RGB(r: 255, g: 59, b: 48), width: 4))
    doc.add(Mark(kind: .step, points: [CGPoint(x: 40, y: 60)], color: RGB(r: 255, g: 59, b: 48), width: 28, n: 1))
    doc.add(Mark(kind: .spotlight, points: [.zero, CGPoint(x: 200, y: 100)]))
    let expected = """
    [{"kind":"line","from":{"x":10.0,"y":20.0},"to":{"x":120.0,"y":20.0},"color":[255,59,48],"width":4.0},\
    {"kind":"step","at":{"x":40.0,"y":60.0},"n":1,"color":[255,59,48],"size":28.0},\
    {"kind":"spotlight","a":{"x":0.0,"y":0.0},"b":{"x":200.0,"y":100.0}}]
    """
    #expect(json(try doc.annotationsJSON()) == json(expected))
}

@Test func cropIsClampedUndoableAndEncoded() throws {
    var doc = EditorDocument(imageSize: CGSize(width: 300, height: 200))
    doc.setCrop(CGRect(x: 250, y: 150, width: -100, height: 200))
    #expect(doc.crop == CGRect(x: 150, y: 150, width: 100, height: 50))
    #expect(json(try doc.beautifyJSON()) == json("""
    {"backdrop":{"kind":"none"},"padding":48,"radius":12,"shadow":true,\
    "crop":[{"x":150,"y":150},{"x":250,"y":200}]}
    """))
    doc.undo()
    #expect(doc.crop == nil)
    // Wholly outside the picture: no crop, and no undo step for nothing.
    doc.setCrop(CGRect(x: 400, y: 400, width: 10, height: 10))
    #expect(doc.crop == nil && !doc.canUndo)
}

@Test func stepsContinueFromTheHighestNumber() {
    var doc = EditorDocument(imageSize: CGSize(width: 100, height: 100))
    #expect(doc.nextStep == 1)
    doc.add(Mark(kind: .step, points: [.zero], n: 4))
    doc.add(Mark(kind: .step, points: [.zero], n: 2))
    #expect(doc.nextStep == 5)
}

@Test func undoRedoDeleteAndHit() {
    var doc = EditorDocument(imageSize: CGSize(width: 100, height: 100))
    doc.add(Mark(kind: .rect, points: [CGPoint(x: 10, y: 10), CGPoint(x: 30, y: 30)]))
    doc.add(Mark(kind: .rect, points: [CGPoint(x: 20, y: 20), CGPoint(x: 50, y: 50)]))
    #expect(doc.hit(CGPoint(x: 25, y: 25), slop: 0) == 1)
    #expect(doc.hit(CGPoint(x: 90, y: 90), slop: 0) == nil)
    doc.selected = 1
    doc.deleteSelected()
    #expect(doc.marks.count == 1)
    doc.undo()
    #expect(doc.marks.count == 2)
    doc.redo()
    #expect(doc.marks.count == 1)
    #expect(!doc.canRedo)
}

@Test func toolLettersMatchWindows() {
    #expect(EditorTool.allCases.map { String($0.key) }.joined() == "vpalretbhnsc")
    #expect(EditorTool.from(key: "N") == .step)
    #expect(Set(EditorTool.allCases.map(\.key)).count == EditorTool.allCases.count)
}

@Test func revertDropsAnOpenDragWithoutRedo() {
    var doc = EditorDocument(imageSize: CGSize(width: 100, height: 100))
    let mark = Mark(kind: .rect, points: [CGPoint(x: 10, y: 10), CGPoint(x: 30, y: 30)])
    doc.add(mark)
    doc.beginChange()
    doc.replace(0, with: mark.translated(by: CGSize(width: 5, height: 5)))
    doc.revert()
    #expect(doc.marks == [mark])
    #expect(!doc.canRedo)
}
