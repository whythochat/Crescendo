// Renders Crescendo's app icon (1024×1024 PNG) with CoreGraphics.
// The crescendo hairpin (an elongated "<" opening to the right) in the app's
// orange accent on a dark squircle — matching the in-app wordmark.
import CoreGraphics
import ImageIO
import UniformTypeIdentifiers
import Foundation

let S = 1024
let cs = CGColorSpaceCreateDeviceRGB()
guard let ctx = CGContext(data: nil, width: S, height: S, bitsPerComponent: 8,
                          bytesPerRow: 0, space: cs,
                          bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else {
    fatalError("ctx")
}

func color(_ r: Double, _ g: Double, _ b: Double, _ a: Double = 1) -> CGColor {
    CGColor(colorSpace: cs, components: [CGFloat(r), CGFloat(g), CGFloat(b), CGFloat(a)])!
}

// Transparent base.
ctx.clear(CGRect(x: 0, y: 0, width: S, height: S))

// Rounded-square background with a subtle vertical gradient (app palette).
let margin: CGFloat = 90
let rect = CGRect(x: margin, y: margin, width: CGFloat(S) - 2*margin, height: CGFloat(S) - 2*margin)
let radius: CGFloat = 205
let bg = CGPath(roundedRect: rect, cornerWidth: radius, cornerHeight: radius, transform: nil)
ctx.saveGState()
ctx.addPath(bg); ctx.clip()
let grad = CGGradient(colorsSpace: cs,
                      colors: [color(0.137, 0.157, 0.188), color(0.078, 0.090, 0.106)] as CFArray,
                      locations: [0, 1])!
ctx.drawLinearGradient(grad, start: CGPoint(x: 0, y: CGFloat(S)),
                       end: CGPoint(x: 0, y: 0), options: [])
ctx.restoreGState()

// Crescendo hairpin in the accent orange (#FF9E20), spanning the icon.
let accent = color(1.0, 0.6196, 0.1255)
let tipX = rect.minX + rect.width * 0.18
let rightX = rect.maxX - rect.width * 0.12
let midY = rect.midY
let half = rect.height * 0.27
ctx.setStrokeColor(accent)
ctx.setLineWidth(rect.width * 0.072)
ctx.setLineCap(.round)
ctx.setLineJoin(.round)
ctx.move(to: CGPoint(x: rightX, y: midY + half))
ctx.addLine(to: CGPoint(x: tipX, y: midY))
ctx.addLine(to: CGPoint(x: rightX, y: midY - half))
ctx.strokePath()

guard let img = ctx.makeImage() else { fatalError("img") }
let out = URL(fileURLWithPath: CommandLine.arguments[1])
guard let dest = CGImageDestinationCreateWithURL(out as CFURL, UTType.png.identifier as CFString, 1, nil) else {
    fatalError("dest")
}
CGImageDestinationAddImage(dest, img, nil)
CGImageDestinationFinalize(dest)
print("wrote \(out.path)")
