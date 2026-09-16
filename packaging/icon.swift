// Draws the app icon: a thick hardcover book seen from a 3/4 angle, no text.
// Usage: swift icon.swift <size> <out.png> [--template]
import AppKit

let size = Int(CommandLine.arguments[1])!
let out = CommandLine.arguments[2]
let template = CommandLine.arguments.contains("--template")

let s = CGFloat(size)
func p(_ x: CGFloat, _ y: CGFloat) -> NSPoint { NSPoint(x: x * s, y: (1 - y) * s) }
func path(_ pts: [NSPoint]) -> NSBezierPath {
    let path = NSBezierPath()
    path.move(to: pts[0])
    pts.dropFirst().forEach { path.line(to: $0) }
    path.close()
    return path
}

let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size,
                           bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                           colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)

// Cover (top face), then the two visible side faces below it: the page block
// on the right and the spine on the left.
let a = p(0.06, 0.26), b = p(0.62, 0.05), c = p(0.95, 0.52), d = p(0.38, 0.73)
let thickness: CGFloat = 0.155
let aDown = p(0.06, 0.26 + thickness), dDown = p(0.38, 0.73 + thickness)
let cDown = p(0.95, 0.52 + thickness)

let cover = template ? NSColor.white : NSColor(srgbRed: 0.64, green: 0.47, blue: 0.37, alpha: 1)
let spine = template ? NSColor.white : NSColor(srgbRed: 0.53, green: 0.38, blue: 0.29, alpha: 1)
let pages = template ? NSColor.white : NSColor(srgbRed: 0.90, green: 0.89, blue: 0.82, alpha: 1)
let edge  = template ? NSColor.clear : NSColor(srgbRed: 0.45, green: 0.32, blue: 0.24, alpha: 1)

// Back to front: the two side faces under the cover, then the cover itself.
// Left-lower edge is the spine, right-lower edge is the page block, and the
// cover overhangs both slightly, the way a hardcover does.
let coverEdge: CGFloat = 0.028

// Spine face (left-lower).
spine.setFill()
path([a, d, dDown, aDown]).fill()

// Cover's own thickness along the page side, then the pages below it.
cover.setFill()
path([d, c, p(0.95, 0.52 + coverEdge), p(0.38, 0.73 + coverEdge)]).fill()
pages.setFill()
path([p(0.395, 0.745 + coverEdge), p(0.935, 0.545 + coverEdge),
      p(0.935, 0.545 + thickness), p(0.395, 0.745 + thickness)]).fill()
if !template {
    edge.withAlphaComponent(0.28).setStroke()
    let lines = 12
    for i in 1...lines {
        let t = coverEdge + (thickness - coverEdge) * CGFloat(i) / CGFloat(lines + 1)
        let line = NSBezierPath()
        line.move(to: p(0.395, 0.745 + t)); line.line(to: p(0.935, 0.545 + t))
        line.lineWidth = s * 0.0035
        line.stroke()
    }
    // Bottom cover peeking out under the page block.
    spine.setFill()
    path([p(0.39, 0.745 + thickness), p(0.94, 0.545 + thickness),
          p(0.94, 0.545 + thickness + 0.03), p(0.39, 0.745 + thickness + 0.03)]).fill()
}

// Top cover.
cover.setFill()
path([a, b, c, d]).fill()
if !template {
    edge.withAlphaComponent(0.45).setStroke()
    let outline = path([a, b, c, d]); outline.lineWidth = s * 0.005; outline.stroke()
}

if template {
    // A flat white silhouette reads as a box; carve thin transparent gaps
    // along the internal edges so the cover, spine and pages stay legible
    // at menu-bar size.
    NSGraphicsContext.current?.compositingOperation = .clear
    NSColor.black.setStroke()
    func carve(_ from: NSPoint, _ to: NSPoint, _ width: CGFloat) {
        let line = NSBezierPath()
        line.move(to: from); line.line(to: to); line.lineWidth = s * width
        line.stroke()
    }
    carve(a, d, 0.035)                                    // cover / spine
    carve(d, c, 0.035)                                    // cover / pages
    carve(p(0.38, 0.73 + coverEdge), p(0.95, 0.52 + coverEdge), 0.03)  // page top
    carve(p(0.38, 0.73 + thickness), p(0.95, 0.52 + thickness), 0.03)  // page bottom
    NSGraphicsContext.current?.compositingOperation = .sourceOver
}

NSGraphicsContext.restoreGraphicsState()
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: out))
print("wrote \(out)")
