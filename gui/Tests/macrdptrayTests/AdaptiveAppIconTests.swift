import AppKit
import ImageIO
import XCTest
@testable import macrdptray

final class AdaptiveAppIconTests: XCTestCase {
    private func sample(_ image: CGImage, _ x: CGFloat, _ y: CGFloat) throws -> NSColor {
        let pixel = try XCTUnwrap(image.cropping(to: CGRect(x: x, y: y, width: 1, height: 1)))
        return try XCTUnwrap(NSBitmapImageRep(cgImage: pixel).colorAt(x: 0, y: 0)?.usingColorSpace(.sRGB))
    }

    func testPlateTracksAppearanceWhileTheMonitorAndBadgeStayIntact() throws {
        let root = (0..<4).reduce(URL(fileURLWithPath: #filePath)) { url, _ in url.deletingLastPathComponent() }
        let file = root.appendingPathComponent("packaging/icon.png")
        let source = try XCTUnwrap(CGImageSourceCreateWithURL(file as CFURL, nil))
        let png = try XCTUnwrap(CGImageSourceCreateImageAtIndex(source, 0, nil))
        let light = try XCTUnwrap(AdaptiveAppIcon.render(png, dark: false))
        let dark = try XCTUnwrap(AdaptiveAppIcon.render(png, dark: true))
        for image in [light, dark] {
            for x: CGFloat in [0, 1253] {
                for y: CGFloat in [0, 1253] {
                    XCTAssertEqual(try sample(image, x, y).alphaComponent, 0)
                }
            }
            for (x, y): (CGFloat, CGFloat) in [(620, 330), (620, 814), (895, 620)] {
                let actual = try sample(image, x, y)
                let original = try sample(png, x, y)
                XCTAssertEqual(actual.redComponent, original.redComponent, accuracy: 0.015)
                XCTAssertEqual(actual.greenComponent, original.greenComponent, accuracy: 0.015)
                XCTAssertEqual(actual.blueComponent, original.blueComponent, accuracy: 0.015)
            }
        }
        XCTAssertGreaterThan(try sample(light, 105, 617).redComponent, 0.8)
        XCTAssertLessThan(try sample(dark, 105, 617).redComponent, 0.2)
        // The original silver 'm' must also be legible on the light plate.
        XCTAssertLessThan(try sample(light, 370, 945).redComponent, 0.35)
        XCTAssertGreaterThan(try sample(dark, 370, 945).redComponent, 0.8)
    }
}
