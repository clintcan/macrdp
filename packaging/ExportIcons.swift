import CoreGraphics
import Darwin
import Foundation
import ImageIO

/// Export full-bleed artwork. Icon Composer applies the platform mask.
@main
enum ExportIcons {
    static func fail(_ message: String) -> Never {
        FileHandle.standardError.write(Data("ExportIcons: \(message)\n".utf8))
        exit(1)
    }

    static func main() throws {
        let args = CommandLine.arguments
        guard args.count == 3 else { fail("expected icon.png and an output directory") }
        let input = URL(fileURLWithPath: args[1])
        let output = URL(fileURLWithPath: args[2], isDirectory: true)
        try FileManager.default.createDirectory(at: output, withIntermediateDirectories: true)
        guard let source = CGImageSourceCreateWithURL(input as CFURL, nil),
              let png = CGImageSourceCreateImageAtIndex(source, 0, nil),
              let rgb = CGColorSpace(name: CGColorSpace.sRGB) else { fail("cannot load \(input.path)") }

        for dark in [false, true] {
            let file = output.appendingPathComponent(dark ? "Dark.png" : "Light.png")
            let colors = dark ? [
                CGColor(srgbRed: 0.20, green: 0.23, blue: 0.30, alpha: 1),
                CGColor(srgbRed: 0.07, green: 0.09, blue: 0.13, alpha: 1)
            ] : [
                CGColor(srgbRed: 0.97, green: 0.98, blue: 1.00, alpha: 1),
                CGColor(srgbRed: 0.82, green: 0.86, blue: 0.92, alpha: 1)
            ]
            guard let icon = AdaptiveAppIcon.render(png, dark: dark),
                  let gradient = CGGradient(colorsSpace: rgb, colors: colors as CFArray, locations: nil),
                  let canvas = CGContext(data: nil, width: 1024, height: 1024, bitsPerComponent: 8,
                                         bytesPerRow: 0, space: rgb, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
            else { fail("cannot render \(file.lastPathComponent)") }

            // Backfill transparent corners without zooming or cropping the square artwork.
            canvas.drawLinearGradient(gradient, start: CGPoint(x: 0, y: 1024), end: .zero, options: [])
            canvas.interpolationQuality = .high
            canvas.draw(icon, in: CGRect(x: 0, y: 0, width: 1024, height: 1024))
            guard let image = canvas.makeImage(),
                  let dst = CGImageDestinationCreateWithURL(file as CFURL, "public.png" as CFString, 1, nil)
            else { fail("cannot create \(file.path)") }
            CGImageDestinationAddImage(dst, image, nil)
            guard CGImageDestinationFinalize(dst) else { fail("cannot write \(file.path)") }
        }
    }
}
