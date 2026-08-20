// Renders Crescendo's app icon (1024×1024 PNG) with CoreGraphics.
// Minimal: dark rounded square, accent equalizer bars.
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

// Rounded-square background with a subtle vertical gradient.
let margin: CGFloat = 90
let rect = CGRect(x: margin, y: margin, width: CGFloat(S) - 2*margin, height: CGFloat(S) - 2*margin)
let radius: CGFloat = 205
let bg = CGPath(roundedRect: rect, cornerWidth: radius, cornerHeight: radius, transform: nil)
ctx.saveGState()
ctx.addPath(bg); ctx.clip()
let grad = CGGradient(colorsSpace: cs,
                      colors: [color(0.13, 0.14, 0.17), color(0.07, 0.07, 0.09)] as CFArray,
                      locations: [0, 1])!
ctx.drawLinearGradient(grad, start: CGPoint(x: 0, y: CGFloat(S)),
                       end: CGPoint(x: 0, y: 0), options: [])
ctx.restoreGState()

// Equalizer bars in the accent color.
let accent = color(0.47, 0.667, 1.0)
let barCount = 5
let heights: [CGFloat] = [0.34, 0.62, 0.90, 0.52, 0.42] // fraction of usable height
let usableW = rect.width * 0.52
let barW = usableW / CGFloat(barCount) * 0.58
let gap = (usableW - barW * CGFloat(barCount)) / CGFloat(barCount - 1)
let startX = rect.midX - usableW / 2
let baseY = rect.midY - rect.height * 0.30
let maxH = rect.height * 0.60

ctx.setFillColor(accent)
for i in 0..<barCount {
    let x = startX + CGFloat(i) * (barW + gap)
    let h = maxH * heights[i]
    let bar = CGRect(x: x, y: baseY, width: barW, height: h)
    let p = CGPath(roundedRect: bar, cornerWidth: barW/2, cornerHeight: barW/2, transform: nil)
    ctx.addPath(p); ctx.fillPath()
}

guard let img = ctx.makeImage() else { fatalError("img") }
let out = URL(fileURLWithPath: CommandLine.arguments[1])
guard let dest = CGImageDestinationCreateWithURL(out as CFURL, UTType.png.identifier as CFString, 1, nil) else {
    fatalError("dest")
}
CGImageDestinationAddImage(dest, img, nil)
CGImageDestinationFinalize(dest)
print("wrote \(out.path)")
