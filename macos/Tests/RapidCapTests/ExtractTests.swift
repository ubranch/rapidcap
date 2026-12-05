// Pure logic of Copy text: line joining, link detection, and a QR code
// decoded from a generated picture.

import CoreImage
import Foundation
import Testing
@testable import RapidCap

@Test func joinsLinesTopToBottom() {
    let lines = [
        TextLine(text: "second", box: CGRect(x: 0.1, y: 0.4, width: 0.3, height: 0.1)),
        TextLine(text: "first", box: CGRect(x: 0.1, y: 0.7, width: 0.3, height: 0.1)),
        TextLine(text: "  ", box: CGRect(x: 0.1, y: 0.1, width: 0.3, height: 0.1)),
    ]
    #expect(Extract.joinLines(lines) == "first\nsecond")
}

@Test func joinsPiecesOfOneRowLeftToRight() {
    let lines = [
        TextLine(text: "right", box: CGRect(x: 0.6, y: 0.52, width: 0.2, height: 0.1)),
        TextLine(text: "left", box: CGRect(x: 0.1, y: 0.5, width: 0.2, height: 0.1)),
        TextLine(text: "below", box: CGRect(x: 0.1, y: 0.2, width: 0.2, height: 0.1)),
    ]
    #expect(Extract.joinLines(lines) == "left right\nbelow")
}

@Test func linksAreWebOrMailOnly() {
    #expect(Extract.link(" https://example.com/a ") == URL(string: "https://example.com/a"))
    #expect(Extract.link("mailto:a@b.uz") != nil)
    #expect(Extract.link("WIFI:S:home;;") == nil)
    #expect(Extract.link("just text") == nil)
}

@Test func decodesGeneratedQR() async throws {
    let filter = try #require(CIFilter(name: "CIQRCodeGenerator"))
    filter.setValue(Data("https://rapidcap.uz".utf8), forKey: "inputMessage")
    let code = try #require(filter.outputImage).transformed(by: CGAffineTransform(scaleX: 8, y: 8))
    // A quiet zone of white around the code, the way a screen shows it.
    let white = CIImage(color: .white).cropped(to: code.extent.insetBy(dx: -40, dy: -40))
    let picture = code.composited(over: white)
    let image = try #require(CIContext().createCGImage(picture, from: picture.extent))
    #expect(await Extract.run(image) == .code("https://rapidcap.uz", qr: true))
}
