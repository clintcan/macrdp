import AppKit
import ImageIO

/// The common PNG contains the entire navy plate, including opaque black corners.
/// Adapt only that artwork. A custom .icns or an older server keeps its Finder icon.
enum AdaptiveAppIcon {
    private static let cache = NSCache<NSString, NSImage>()

    static func image(for appURL: URL, dark: Bool) -> NSImage {
        let key = "\(appURL.path)#\(dark)" as NSString
        if let cached = cache.object(forKey: key) { return cached }
        let url = appURL.appendingPathComponent("Contents/Resources/macrdp-icon.png")
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
              let png = CGImageSourceCreateImageAtIndex(source, 0, nil),
              let icon = render(png, dark: dark) else {
            return NSWorkspace.shared.icon(forFile: appURL.path)
        }
        let result = NSImage(cgImage: icon, size: NSSize(width: 512, height: 512))
        cache.setObject(result, forKey: key)
        return result
    }

    // Coordinates below match packaging/icon.png at its native size. Keep the
    // monitor, stand and circular badge at their exact position in both modes.
    static func render(_ png: CGImage, dark: Bool) -> CGImage? {
        guard png.width == 1254, png.height == 1254,
              let rgb = CGColorSpace(name: CGColorSpace.sRGB),
              let canvas = CGContext(data: nil, width: png.width, height: png.height,
                                     bitsPerComponent: 8, bytesPerRow: 0, space: rgb,
                                     bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
        let bounds = CGRect(x: 0, y: 0, width: 1254, height: 1254)
        let plate = CGPath(roundedRect: bounds.insetBy(dx: 22, dy: 13),
                           cornerWidth: 275, cornerHeight: 275, transform: nil)
        canvas.addPath(plate)
        canvas.clip()
        if dark {
            canvas.draw(png, in: bounds)
        } else {
            guard let wordmark = wordmarkMask(png),
                  let gradient = CGGradient(colorsSpace: rgb, colors: [
                    CGColor(srgbRed: 0.97, green: 0.98, blue: 1.0, alpha: 1),
                    CGColor(srgbRed: 0.82, green: 0.86, blue: 0.92, alpha: 1)
                  ] as CFArray, locations: nil) else { return nil }
            canvas.drawLinearGradient(gradient, start: CGPoint(x: 0, y: 1254), end: .zero, options: [])

            // Draw only the original foreground through its silhouette. AppKit's
            // unflipped drawing coordinates count from the bottom of the PNG.
            let monitor = CGPath(roundedRect: CGRect(x: 244, y: 505, width: 770, height: 563),
                                 cornerWidth: 20, cornerHeight: 20, transform: nil)
            let badge = CGPath(ellipseIn: CGRect(x: 782, y: 455, width: 324, height: 327), transform: nil)
            let stand = CGMutablePath()
            stand.move(to: CGPoint(x: 531, y: 505))
            stand.addLine(to: CGPoint(x: 523, y: 441))
            stand.addQuadCurve(to: CGPoint(x: 510, y: 426), control: CGPoint(x: 522, y: 430))
            stand.addLine(to: CGPoint(x: 473, y: 413))
            stand.addLine(to: CGPoint(x: 473, y: 403))
            stand.addLine(to: CGPoint(x: 781, y: 403))
            stand.addLine(to: CGPoint(x: 781, y: 413))
            stand.addLine(to: CGPoint(x: 744, y: 426))
            stand.addQuadCurve(to: CGPoint(x: 731, y: 441), control: CGPoint(x: 733, y: 430))
            stand.addLine(to: CGPoint(x: 723, y: 505))
            stand.closeSubpath()

            canvas.saveGState()
            canvas.setShadow(offset: CGSize(width: 0, height: -12), blur: 22,
                             color: CGColor(gray: 0.08, alpha: 0.26))
            let shapes: [CGPath] = [monitor, stand, badge]
            for path in shapes { canvas.addPath(path) }
            canvas.fillPath()
            canvas.restoreGState()
            for path in shapes {
                canvas.saveGState()
                canvas.addPath(path)
                canvas.clip()
                canvas.draw(png, in: bounds)
                canvas.restoreGState()
            }

            // The silver letters disappear on a light plate. Use the original
            // glyphs as a mask, in navy and bronze, including the fine rule.
            canvas.saveGState()
            canvas.clip(to: CGRect(x: 290, y: 144, width: 680, height: 230), mask: wordmark)
            canvas.setFillColor(CGColor(srgbRed: 0.53, green: 0.32, blue: 0.13, alpha: 1))
            canvas.fill(bounds)
            canvas.setFillColor(CGColor(srgbRed: 0.11, green: 0.16, blue: 0.24, alpha: 1))
            canvas.fill(CGRect(x: 290, y: 185, width: 378, height: 189))
            canvas.restoreGState()
        }
        // A narrow warm edge follows the trim on the source and hides any
        // black fringe left by the baked-in square corners.
        canvas.setStrokeColor(CGColor(srgbRed: 0.77, green: 0.62, blue: 0.44, alpha: 0.85))
        canvas.setLineWidth(9)
        canvas.addPath(plate)
        canvas.strokePath()
        return canvas.makeImage()
    }

    private static func wordmarkMask(_ png: CGImage) -> CGImage? {
        guard let crop = png.cropping(to: CGRect(x: 290, y: 880, width: 680, height: 230)),
              let mask = CGContext(data: nil, width: crop.width, height: crop.height,
                                   bitsPerComponent: 8, bytesPerRow: crop.width,
                                   space: CGColorSpaceCreateDeviceGray(), bitmapInfo: 0),
              let pixels = mask.data?.assumingMemoryBound(to: UInt8.self) else { return nil }
        mask.draw(crop, in: CGRect(x: 0, y: 0, width: 680, height: 230))
        for i in 0..<(crop.width * crop.height) {
            // Subtract the navy floor, retaining the anti-aliased letter edges.
            pixels[i] = UInt8(clamping: (Int(pixels[i]) - 32) * 2)
        }
        return mask.makeImage()
    }
}
