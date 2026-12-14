#!/usr/bin/env bash
set -euo pipefail

# Draws the background of Bruk's disk image window as a Retina-ready TIFF, after the app icon:
# Applications is the light at the top, the icon's three chevrons grow up toward it, and Bruk.app
# stands below them as the trunk, in a clearing among the icon's trees. Finder draws icon labels
# in black over a background picture whatever the appearance, so the picture stays light where
# the labels sit.
#
# The layout comes from scripts/make-dmg.sh: the window's content size and how far down Finder
# centers Applications and Bruk.app, in points, both in the middle of the window.

usage="usage: make-dmg-background.sh <output.tiff> <width> <height> <applications-y> <app-y>"
OUTPUT_TIFF="${1:?$usage}"
WIDTH="${2:?$usage}"
HEIGHT="${3:?$usage}"
APPLICATIONS_Y="${4:?$usage}"
APP_Y="${5:?$usage}"

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/bruk-dmg-background.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT

SWIFT_CACHE_DIR="${TMP_DIR}/swift-module-cache"
mkdir -p "$SWIFT_CACHE_DIR" "$(dirname "$OUTPUT_TIFF")"

swift -module-cache-path "$SWIFT_CACHE_DIR" - "$TMP_DIR" "$WIDTH" "$HEIGHT" "$APPLICATIONS_Y" "$APP_Y" <<'SWIFT'
import AppKit

let args = CommandLine.arguments
guard args.count == 6,
      let width = Double(args[2]), let height = Double(args[3]),
      let applicationsY = Double(args[4]), let appY = Double(args[5]) else {
    fputs("error: expected <directory> <width> <height> <applications-y> <app-y>\n", stderr)
    exit(1)
}
let directory = URL(fileURLWithPath: args[1])

// Finder's title bar is 32 points tall from macOS 26 and 28 before, and scripts/make-dmg-layout.py
// sizes the window for 32, so the picture runs on below the content Finder shows.
let canvas = CGSize(width: width, height: height + 40)
let centerX = width / 2
let srgb = CGColorSpace(name: CGColorSpace.sRGB)!

func color(_ hex: UInt32, _ alpha: CGFloat = 1) -> CGColor {
    CGColor(
        srgbRed: CGFloat((hex >> 16) & 0xff) / 255,
        green: CGFloat((hex >> 8) & 0xff) / 255,
        blue: CGFloat(hex & 0xff) / 255,
        alpha: alpha
    )
}

// The app icon's colors (assets/icon.svg), and a sun's golds to go with them.
let forest: UInt32 = 0x22362e
let cream: UInt32 = 0xede7d8
let sunlight: UInt32 = 0xfff3c4
let gold: UInt32 = 0xffd45e
let amber: UInt32 = 0xeab23a

func radialGradient(_ ctx: CGContext, at center: CGPoint, radius: CGFloat, _ stops: [(CGFloat, CGColor)]) {
    let gradient = CGGradient(colorsSpace: srgb, colors: stops.map { $0.1 } as CFArray, locations: stops.map { $0.0 })!
    ctx.drawRadialGradient(gradient, startCenter: center, startRadius: 0, endCenter: center, endRadius: radius, options: [])
}

func glow(_ ctx: CGContext, at center: CGPoint, radius: CGFloat, _ hex: UInt32, _ alpha: CGFloat) {
    radialGradient(ctx, at: center, radius: radius, [(0, color(hex, alpha)), (0.45, color(hex, alpha * 0.45)), (1, color(hex, 0))])
}

// The tree in the app icon: three chevrons and a trunk, as points from its apex (0, 0) to the foot
// of its trunk (0, 1).
let chevronStrokes: [[CGPoint]] = [
    [CGPoint(x: -0.2045, y: 0.184), CGPoint(x: 0, y: 0), CGPoint(x: 0.2045, y: 0.184)],
    [CGPoint(x: -0.3253, y: 0.5446), CGPoint(x: 0, y: 0.2519), CGPoint(x: 0.3253, y: 0.5446)],
    [CGPoint(x: -0.4461, y: 0.9033), CGPoint(x: 0, y: 0.5019), CGPoint(x: 0.4461, y: 0.9033)],
]
let trunkStroke = [CGPoint(x: 0, y: 0.7807), CGPoint(x: 0, y: 1)]
// How far the lowest chevron's arms reach below the apex.
let chevronsDepth: CGFloat = 0.9033

func stroke(_ ctx: CGContext, _ points: [CGPoint], apex: CGPoint, height: CGFloat) {
    ctx.addLines(between: points.map { CGPoint(x: apex.x + $0.x * height, y: apex.y + $0.y * height) })
}

func tree(_ ctx: CGContext, foot: CGPoint, height: CGFloat, _ hex: UInt32) {
    ctx.saveGState()
    ctx.setStrokeColor(color(hex))
    ctx.setLineWidth(height * 0.0967)
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    let apex = CGPoint(x: foot.x, y: foot.y - height)
    for points in chevronStrokes + [trunkStroke] {
        stroke(ctx, points, apex: apex, height: height)
    }
    ctx.strokePath()
    ctx.restoreGState()
}

// A row of trees around a clearing in the middle, growing taller toward the edges. Their spacing
// and heights vary the same way on every build.
func treeLine(
    _ ctx: CGContext, ground: CGFloat, heights: ClosedRange<CGFloat>, spacing: CGFloat, clearing: CGFloat,
    seed: UInt32, _ hex: UInt32
) {
    var state = seed
    func next() -> CGFloat {
        state = state &* 1_664_525 &+ 1_013_904_223
        return CGFloat(state >> 8) / CGFloat(1 << 24)
    }
    var x = -spacing * next()
    while x < canvas.width + spacing {
        let fromMiddle = abs(x - centerX)
        let treeHeight = heights.lowerBound + (heights.upperBound - heights.lowerBound) * next()
        let footY = ground + 6 * next()
        if fromMiddle > clearing {
            let scale = 0.7 + 0.5 * min(1, (fromMiddle - clearing) / (centerX - clearing))
            tree(ctx, foot: CGPoint(x: x, y: footY), height: treeHeight * scale, hex)
        }
        x += spacing * (0.7 + 0.6 * next())
    }
}

// Applications as the light above the icon's tree: a glowing golden sun, wide enough to hold the
// folder and its label, with a white rim and a faint ring of halo.
let sunRadius: CGFloat = 90
let haloRadius: CGFloat = 112

func sun(_ ctx: CGContext, center: CGPoint) {
    glow(ctx, at: center, radius: 240, gold, 0.42)
    ctx.setStrokeColor(color(amber, 0.4))
    ctx.setLineWidth(1)
    ctx.strokeEllipse(in: CGRect(x: center.x - haloRadius, y: center.y - haloRadius, width: haloRadius * 2, height: haloRadius * 2))
    let radius = sunRadius
    let disk = CGRect(x: center.x - radius, y: center.y - radius, width: radius * 2, height: radius * 2)
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: 4), blur: 24, color: color(amber, 0.45))
    ctx.setFillColor(color(sunlight, 0.9))
    ctx.fillEllipse(in: disk)
    ctx.restoreGState()
    ctx.saveGState()
    ctx.addEllipse(in: disk)
    ctx.clip()
    radialGradient(ctx, at: CGPoint(x: center.x, y: center.y - 10), radius: radius * 1.1, [
        (0, color(0xffffff, 0.95)), (0.55, color(sunlight, 0.95)), (1, color(gold, 0.95)),
    ])
    ctx.restoreGState()
    ctx.setStrokeColor(color(0xffffff, 0.85))
    ctx.setLineWidth(1.5)
    ctx.strokeEllipse(in: disk.insetBy(dx: 0.75, dy: 0.75))
}

// The icon's three chevrons between the sun and Bruk.app, its trunk, pointing up and stronger
// toward the light.
func chevrons(_ ctx: CGContext, top: CGFloat, height: CGFloat) {
    ctx.saveGState()
    ctx.setLineWidth(height * 0.075)
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    let apex = CGPoint(x: centerX, y: top)
    for (points, alpha) in zip(chevronStrokes, [0.9, 0.5, 0.22]) {
        ctx.setStrokeColor(color(forest, CGFloat(alpha)))
        stroke(ctx, points, apex: apex, height: height)
        ctx.strokePath()
    }
    ctx.restoreGState()
}

func caption(_ text: String, centeredAt center: CGPoint) {
    let base = NSFont.systemFont(ofSize: 13, weight: .semibold)
    let font = base.fontDescriptor.withDesign(.rounded).flatMap { NSFont(descriptor: $0, size: 13) } ?? base
    let attributed = NSAttributedString(string: text, attributes: [
        .font: font,
        .foregroundColor: NSColor(cgColor: color(forest, 0.72))!,
        .kern: 0.2,
    ])
    let size = attributed.size()
    attributed.draw(at: CGPoint(x: center.x - size.width / 2, y: center.y - size.height / 2))
}

func render(scale: CGFloat) -> Data {
    guard let ctx = CGContext(
        data: nil,
        width: Int(canvas.width * scale),
        height: Int(canvas.height * scale),
        bitsPerComponent: 8,
        bytesPerRow: 0,
        space: srgb,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else {
        fputs("error: failed to create a \(scale)x context\n", stderr)
        exit(1)
    }
    // Points from the top left corner, as Finder places icons.
    ctx.scaleBy(x: scale, y: scale)
    ctx.translateBy(x: 0, y: canvas.height)
    ctx.scaleBy(x: 1, y: -1)
    NSGraphicsContext.current = NSGraphicsContext(cgContext: ctx, flipped: true)

    let paper = CGGradient(
        colorsSpace: srgb,
        colors: [color(0xfcfbf4), color(0xf8f5ec), color(cream)] as CFArray,
        locations: [0, 0.6, 1]
    )!
    ctx.drawLinearGradient(paper, start: .zero, end: CGPoint(x: 0, y: canvas.height), options: [.drawsAfterEndLocation])

    sun(ctx, center: CGPoint(x: centerX, y: applicationsY))

    // The chevrons fill most of the space between the sun's halo and the top of Bruk.app's icon.
    let gapTop = applicationsY + haloRadius
    let gapBottom = appY - 64
    let chevronHeight = min(112, (gapBottom - gapTop) * 0.8 / chevronsDepth)
    chevrons(ctx, top: (gapTop + gapBottom - chevronHeight * chevronsDepth) / 2, height: chevronHeight)

    // A clearing for Bruk.app, between a faint far row of the icon's trees and a nearer one.
    glow(ctx, at: CGPoint(x: centerX, y: appY), radius: 110, 0xffffff, 0.75)
    treeLine(ctx, ground: appY + 72, heights: 22...34, spacing: 22, clearing: 100, seed: 7, 0xd9e2ce)
    treeLine(ctx, ground: height + 16, heights: 44...70, spacing: 50, clearing: 150, seed: 11, 0xc9d5bc)

    caption("Drag Bruk up to Applications to install", centeredAt: CGPoint(x: centerX, y: appY + 100))

    NSGraphicsContext.current = nil
    guard let image = ctx.makeImage() else {
        fputs("error: failed to render the \(scale)x background\n", stderr)
        exit(1)
    }
    let rep = NSBitmapImageRep(cgImage: image)
    // The size in points gives the 2x image twice the 1x image's resolution, which tiffutil checks.
    rep.size = canvas
    guard let png = rep.representation(using: .png, properties: [:]) else {
        fputs("error: failed to encode the \(scale)x background\n", stderr)
        exit(1)
    }
    return png
}

do {
    try render(scale: 1).write(to: directory.appendingPathComponent("background.png"))
    try render(scale: 2).write(to: directory.appendingPathComponent("background@2x.png"))
} catch {
    fputs("error: \(error)\n", stderr)
    exit(1)
}
SWIFT

tiffutil -cathidpicheck "$TMP_DIR/background.png" "$TMP_DIR/background@2x.png" -out "$OUTPUT_TIFF" 2>/dev/null
echo "Generated DMG background at $OUTPUT_TIFF"
