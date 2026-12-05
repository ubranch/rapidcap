// Phase 4 logic: editor frame JSON, trim range, ruler labels, click rings.

import CoreGraphics
import Foundation
import Testing
@testable import RapidCap

private func json(_ text: String) -> NSObject {
    (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? NSObject ?? NSNull()
}

@Test func aFramedPictureEncodesItsBackdropAndClampedSettings() throws {
    var doc = EditorDocument(imageSize: CGSize(width: 300, height: 200))
    doc.frame = EditorFrame(backdrop: .gradient(2), padding: 400, radius: 50, shadow: false)
    #expect(json(try doc.beautifyJSON()) == json("""
    {"backdrop":{"kind":"gradient","index":2},"padding":128,"radius":32,"shadow":false,"crop":null}
    """))
    doc.frame.backdrop = .solid
    let solid = json(try doc.beautifyJSON()) as? NSDictionary
    #expect(solid?["backdrop"] as? NSObject == json(#"{"kind":"solid"}"#))
}

@Test func theFramedRectGrowsByThePaddingOnlyWithABackdrop() {
    var doc = EditorDocument(imageSize: CGSize(width: 100, height: 50))
    #expect(doc.framedRect == CGRect(x: 0, y: 0, width: 100, height: 50))
    doc.frame.backdrop = .gradient(0)
    doc.frame.padding = 10
    #expect(doc.framedRect == CGRect(x: -10, y: -10, width: 120, height: 70))
    doc.setCrop(CGRect(x: 20, y: 10, width: 30, height: 20))
    #expect(doc.framedRect == CGRect(x: 10, y: 0, width: 50, height: 40))
}

@Test func theBackdropListMatchesTheCore() {
    #expect(EditorBackdrop.all.count == 6)
    #expect(EditorBackdrop.all.first == EditorBackdrop.none && EditorBackdrop.all.last == .solid)
}

@Test func trimHandlesStayInOrderAndApart() {
    var range = TrimRange(duration: 5)
    #expect(range.isWhole && !range.canSave)
    range.setFrom(-3)
    #expect(range.from == 0)
    range.setTo(9)
    #expect(range.to == 5)
    range.setTo(2)
    range.setFrom(4)
    #expect(abs(range.from - 1.9) < 1e-9 && range.to == 2)
    #expect(range.canSave)
    // Start dragged to the end of a 5 s clip: the shortest cut still saves.
    var shortest = TrimRange(duration: 5)
    shortest.setFrom(5)
    #expect(abs(shortest.from - 4.9) < 1e-9 && shortest.canSave)
}

@Test func trimClockShowsTenthsRoundedDown() {
    #expect(trimClock(2.19) == "00:02.1")
    #expect(trimClock(65) == "01:05.0")
    #expect(trimClock(3723.95) == "1:02:03.9")
}

@Test func rulerLabelsAndBoxes() {
    #expect(measureDistanceLabel(123) == "123 px")
    #expect(MeasureEdges(left: 2, right: 41, top: 5, bottom: 11).label == "40 x 7")
    let box = measureBox((x: 10, y: 4), (x: 3, y: 9))
    #expect(box.x == 3 && box.y == 4 && box.width == 8 && box.height == 6)
}

@Test func aClickRingGrowsAndFades() {
    let start = ClickRing.look(at: 0), end = ClickRing.look(at: 1), past = ClickRing.look(at: 3)
    #expect(start.radius == ClickRing.startRadius && start.opacity == 1)
    #expect(end.radius == ClickRing.endRadius && end.opacity == 0)
    #expect(past == end)
    #expect(ClickRing.look(at: 0.5).radius > (ClickRing.startRadius + ClickRing.endRadius) / 2)
}
