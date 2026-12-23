// Build Finder's view in the staging directory, before the volume exists.
import AppKit
import ImageIO
import UniformTypeIdentifiers

let srgb = CGColorSpace(name: CGColorSpace.sRGB)!

struct Failure: Error, CustomStringConvertible {
    let description: String
    init(_ message: String) { description = message }
}

extension Data {
    mutating func word(_ value: Int) {
        var n = UInt16(value).bigEndian
        Swift.withUnsafeBytes(of: &n) { append(contentsOf: $0) }
    }

    mutating func long(_ value: Int) {
        var n = UInt32(value).bigEndian
        Swift.withUnsafeBytes(of: &n) { append(contentsOf: $0) }
    }

    mutating func utf16(_ text: String) {
        for unit in text.utf16 { word(Int(unit)) }
    }

    mutating func pascal(_ bytes: Data, capacity: Int) throws {
        guard bytes.count <= capacity else { throw Failure("Finder alias name exceeds \(capacity) bytes") }
        append(UInt8(bytes.count))
        append(bytes)
        append(Data(count: capacity - bytes.count))
    }

    mutating func tag(_ code: Int, _ value: Data) {
        word(code)
        word(value.count)
        append(value)
        if !value.count.isMultiple(of: 2) { append(0) }
    }

    mutating func unicodeTag(_ code: Int, _ value: String) {
        word(code)
        word(2 + 2 * value.utf16.count)
        word(value.utf16.count)
        utf16(value)
    }

    mutating func pad(to offset: Int) throws {
        guard count <= offset else { throw Failure("Finder store block overflow") }
        append(Data(count: offset - count))
    }
}

// Finder positions icons by their centers, in points from the top left. Leave the bottom
// 56 points clear of the caption and labels for people showing the status and path bars.
struct Layout {
    let volume: String
    let background = ".background.tiff"
    let volumeIcon = ".VolumeIcon.icns"
    let width: CGFloat = 480
    let height: CGFloat = 600
    let iconSize: CGFloat = 128
    let textSize: CGFloat = 13
    let applicationsY: CGFloat = 128
    let appY: CGFloat = 410
    var centerX: CGFloat { width / 2 }
    // Finder's title bar was 28 points tall before macOS 26. Extend the picture below
    // the content so a shorter title bar cannot leave a visible strip.
    let titleBar = 32
    var canvas: CGSize { CGSize(width: width, height: height + 40) }

    // A v2 classic alias. The unknown creation dates and file ID are zero. Finder resolves
    // the picture by the volume name and the path at its root.
    func backgroundAlias() throws -> Data {
        let disk = Data(volume.utf8)
        let file = Data(background.utf8)
        var body = Data()
        body.word(0) // file
        try body.pascal(disk, capacity: 27)
        body.long(0)
        body.append(contentsOf: "H+".utf8)
        body.word(0)
        body.long(2) // root directory CNID
        try body.pascal(file, capacity: 63)
        body.append(Data(count: 16)) // file CNID, date, type and creator
        body.long(0xffff_ffff) // no relative path
        body.append(Data(count: 16))
        body.tag(0, disk)
        body.tag(16, Data(count: 8))
        body.tag(17, Data(count: 8))
        body.tag(2, Data("\(volume):\(background)".utf8))
        body.unicodeTag(14, background)
        body.unicodeTag(15, volume)
        body.tag(18, Data("/\(background)".utf8))
        body.tag(19, Data("/Volumes/\(volume)".utf8))
        body.tag(0xffff, Data())
        var alias = Data(count: 4)
        alias.word(body.count + 8)
        alias.word(2)
        alias.append(body)
        return alias
    }

    func store() throws -> Data {
        let window: [String: Any] = [
            "ContainerShowSidebar": false, "PreviewPaneVisibility": false, "ShowPathbar": false,
            "ShowSidebar": false, "ShowStatusBar": false, "ShowTabView": false, "ShowToolbar": false,
            "SidebarWidth": 0,
            "WindowBounds": "{{480, 200}, {\(Int(width)), \(Int(height) + titleBar)}}",
        ]
        let view: [String: Any] = [
            "arrangeBy": "none", "backgroundColorBlue": 1.0, "backgroundColorGreen": 1.0,
            "backgroundColorRed": 1.0, "backgroundImageAlias": try backgroundAlias(),
            "backgroundType": 2, "gridOffsetX": 0.0, "gridOffsetY": 0.0, "gridSpacing": 100.0,
            "iconSize": Double(iconSize), "labelOnBottom": true, "scrollPositionX": 0.0,
            "scrollPositionY": 0.0, "showIconPreview": false, "showItemInfo": false,
            "textSize": Double(textSize), "viewOptionsVersion": 1,
        ]
        func plist(_ value: [String: Any]) throws -> Data {
            try PropertyListSerialization.data(fromPropertyList: value, format: .binary, options: 0)
        }
        var records: [(name: String, code: String, type: String, value: Data)] = [
            (".", "bwsp", "blob", try plist(window)),
            (".", "icvl", "type", Data("icnv".utf8)),
            (".", "icvp", "blob", try plist(view)),
            (".", "vSrn", "long", Data([0, 0, 0, 1])),
        ]
        // Place even the hidden files explicitly, outside the window.
        for (name, x, y) in [
            ("Applications", centerX, applicationsY),
            ("\(volume).app", centerX, appY),
            (background, centerX - 80, height + 160),
            (volumeIcon, centerX + 80, height + 160),
        ] {
            var location = Data()
            for n in [Int(x), Int(y), 0xffff_ffff, 0xffff_0000] { location.long(n) }
            records.append((name, "Iloc", "blob", location))
        }
        records.sort { ($0.name.lowercased(), $0.code) < ($1.name.lowercased(), $1.code) }

        // Finder's buddy allocator uses offsets relative to byte four. DSDB has a single
        // leaf and a 4096-byte page in an 8192-byte allocation.
        let page = 4096
        var data = Data()
        data.long(1)
        data.append(contentsOf: "Bud1".utf8)
        for n in [2048, 2048, 2048, 0x100c, 0x87, 0x200b, 0] { data.long(n) }
        for n in [2, 0, records.count, 1, page] { data.long(n) } // DSDB
        try data.pad(to: 4 + 2048)
        // Block table: root, DSDB and leaf. Low five bits hold log2 of the allocation.
        for n in [3, 0, 2048 | 11, 32 | 5, 8192 | 13] { data.long(n) }
        data.append(Data(count: (256 - 3) * 4))
        data.long(1)
        data.append(4)
        data.append(contentsOf: "DSDB".utf8)
        data.long(1)
        for width in 0..<32 {
            if (6...10).contains(width) || width == 12 || (14...30).contains(width) {
                data.long(1)
                data.long(1 << width)
            } else {
                data.long(0)
            }
        }
        try data.pad(to: 4 + 8192)
        let leaf = data.count
        data.long(0)
        data.long(records.count)
        for record in records {
            data.long(record.name.utf16.count)
            data.utf16(record.name)
            data.append(contentsOf: record.code.utf8)
            data.append(contentsOf: record.type.utf8)
            if record.type == "blob" { data.long(record.value.count) }
            data.append(record.value)
        }
        guard data.count <= leaf + page else { throw Failure("Finder records exceed one page") }
        try data.pad(to: 4 + 16384)
        return data
    }

    // Finder draws black labels even in Dark Mode, so the background stays light behind them.
    func color(_ hex: UInt32, _ alpha: CGFloat = 1) -> CGColor {
        CGColor(
            srgbRed: CGFloat((hex >> 16) & 0xff) / 255,
            green: CGFloat((hex >> 8) & 0xff) / 255,
            blue: CGFloat(hex & 0xff) / 255,
            alpha: alpha
        )
    }

    // The app icon's green (assets/icon.svg), and a sun's golds to go with it.
    let forest: UInt32 = 0x22362e
    let gold: UInt32 = 0xffd45e
    let amber: UInt32 = 0xeab23a

    func radialGradient(_ ctx: CGContext, at center: CGPoint, radius: CGFloat, _ stops: [(CGFloat, CGColor)]) {
        let gradient = CGGradient(colorsSpace: srgb, colors: stops.map { $0.1 } as CFArray, locations: stops.map { $0.0 })!
        ctx.drawRadialGradient(gradient, startCenter: center, startRadius: 0, endCenter: center, endRadius: radius, options: [])
    }

    // Ease the light out along a curve, as a few straight steps would show as rings.
    func glow(_ ctx: CGContext, at center: CGPoint, radius: CGFloat, _ hex: UInt32, _ alpha: CGFloat) {
        radialGradient(ctx, at: center, radius: radius, (0...16).map { step in
            let distance = CGFloat(step) / 16
            return (distance, color(hex, alpha * (1 - distance) * (1 - distance)))
        })
    }

    // A ridge of conifers that dips in the middle, around Bruk.app's label and the caption. The trees
    // grow taller toward the edges. Their spacing and heights vary the same way on every build.
    func ridge(
        _ ctx: CGContext, edge: CGFloat, middle: CGFloat, heights: ClosedRange<CGFloat>, spacing: CGFloat,
        seed: UInt32, _ hex: UInt32
    ) {
        var state = seed
        func next() -> CGFloat {
            state = state &* 1_664_525 &+ 1_013_904_223
            return CGFloat(state >> 8) / CGFloat(1 << 24)
        }
        func fromMiddle(_ x: CGFloat) -> CGFloat { min(1, abs(x - centerX) / centerX) }
        func ground(_ x: CGFloat) -> CGFloat {
            let t = fromMiddle(x)
            return middle + (edge - middle) * t * t * (3 - 2 * t)
        }

        ctx.setFillColor(color(hex))
        ctx.move(to: CGPoint(x: 0, y: canvas.height))
        for x in stride(from: 0, through: canvas.width, by: 5) {
            ctx.addLine(to: CGPoint(x: x, y: ground(x)))
        }
        ctx.addLine(to: CGPoint(x: canvas.width, y: canvas.height))
        ctx.closePath()
        ctx.fillPath()

        // Three overlapping tiers, as fractions of the tree's height: top, bottom and half the width.
        let tiers: [(top: CGFloat, bottom: CGFloat, half: CGFloat)] = [(0, 0.42, 0.15), (0.24, 0.7, 0.22), (0.48, 1, 0.29)]
        var x = -spacing * next()
        while x < canvas.width + spacing {
            let size = heights.lowerBound + (heights.upperBound - heights.lowerBound) * next()
            let treeHeight = size * (0.45 + 0.55 * fromMiddle(x))
            // Sink the foot a little, so no gap shows on a slope.
            let apex = ground(x) + 3 - treeHeight
            for tier in tiers {
                ctx.move(to: CGPoint(x: x, y: apex + treeHeight * tier.top))
                ctx.addLine(to: CGPoint(x: x + treeHeight * tier.half, y: apex + treeHeight * tier.bottom))
                ctx.addLine(to: CGPoint(x: x - treeHeight * tier.half, y: apex + treeHeight * tier.bottom))
                ctx.closePath()
                ctx.fillPath()
            }
            x += spacing * (0.6 + 0.8 * next())
        }
    }

    // Applications as the sun that grows the forest: a golden disk that holds the folder and its
    // label, inside a thin ring, with its light falling down the window.
    let sunRadius: CGFloat = 93
    let ringRadius: CGFloat = 110
    // The middle of the folder and its label together, below the middle of the icon.
    var sunY: CGFloat { applicationsY + 15 }

    func sun(_ ctx: CGContext) {
        func circle(_ radius: CGFloat) -> CGRect {
            CGRect(x: centerX - radius, y: sunY - radius, width: radius * 2, height: radius * 2)
        }
        let center = CGPoint(x: centerX, y: sunY)
        glow(ctx, at: center, radius: 400, gold, 0.5)
        ctx.setStrokeColor(color(amber, 0.45))
        ctx.setLineWidth(1)
        ctx.strokeEllipse(in: circle(ringRadius))
        ctx.saveGState()
        ctx.addEllipse(in: circle(sunRadius))
        ctx.clip()
        radialGradient(ctx, at: center, radius: sunRadius * 1.02, [
            (0, color(0xffffff)), (0.5, color(0xfffae6)), (0.82, color(0xffeaa6)), (1, color(gold)),
        ])
        ctx.restoreGState()
    }

    // The app icon's three chevrons, as points from the apex of its tree (0, 0) to the foot of its
    // trunk (0, 1).
    let chevronStrokes: [[CGPoint]] = [
        [CGPoint(x: -0.2045, y: 0.184), CGPoint(x: 0, y: 0), CGPoint(x: 0.2045, y: 0.184)],
        [CGPoint(x: -0.3253, y: 0.5446), CGPoint(x: 0, y: 0.2519), CGPoint(x: 0.3253, y: 0.5446)],
        [CGPoint(x: -0.4461, y: 0.9033), CGPoint(x: 0, y: 0.5019), CGPoint(x: 0.4461, y: 0.9033)],
    ]
    // How far the lowest chevron's arms reach below the apex.
    let chevronsDepth: CGFloat = 0.9033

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
            ctx.addLines(between: points.map { CGPoint(x: apex.x + $0.x * height, y: apex.y + $0.y * height) })
            ctx.strokePath()
        }
        ctx.restoreGState()
    }

    func caption(_ text: String, centeredAt center: CGPoint) {
        let base = NSFont.systemFont(ofSize: textSize, weight: .semibold)
        let font = base.fontDescriptor.withDesign(.rounded).flatMap { NSFont(descriptor: $0, size: textSize) } ?? base
        let attributed = NSAttributedString(string: text, attributes: [
            .font: font,
            .foregroundColor: NSColor(cgColor: color(forest, 0.72))!,
            .kern: 0.2,
        ])
        let size = attributed.size()
        attributed.draw(at: CGPoint(x: center.x - size.width / 2, y: center.y - size.height / 2))
    }

    func render(scale: CGFloat) throws -> CGImage {
        guard let ctx = CGContext(
            data: nil,
            width: Int(canvas.width * scale),
            height: Int(canvas.height * scale),
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: srgb,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else {
            throw Failure("failed to create a \(scale)x context")
        }
        // Points from the top left corner, as Finder places icons.
        ctx.scaleBy(x: scale, y: scale)
        ctx.translateBy(x: 0, y: canvas.height)
        ctx.scaleBy(x: 1, y: -1)
        NSGraphicsContext.current = NSGraphicsContext(cgContext: ctx, flipped: true)

        let paper = CGGradient(
            colorsSpace: srgb,
            colors: [color(0xfdfbf2), color(0xfaf6ea), color(0xf3eedd)] as CFArray,
            locations: [0, 0.6, 1]
        )!
        ctx.drawLinearGradient(paper, start: .zero, end: CGPoint(x: 0, y: canvas.height), options: [.drawsAfterEndLocation])

        sun(ctx)

        // The chevrons float between the sun's ring and the top of Bruk.app's icon.
        let gapTop = sunY + ringRadius
        let gapBottom = appY - iconSize / 2
        let chevronHeight: CGFloat = 74
        chevrons(ctx, top: (gapTop + gapBottom - chevronHeight * chevronsDepth) / 2, height: chevronHeight)

        // Three ridges, from far and pale to near and green, warmed by the sun around the middle.
        ridge(ctx, edge: 482, middle: 566, heights: 26...42, spacing: 15, seed: 7, 0xe6e6c4)
        ridge(ctx, edge: 532, middle: 586, heights: 40...70, spacing: 24, seed: 11, 0xcfdab6)
        ridge(ctx, edge: 592, middle: 616, heights: 50...90, spacing: 34, seed: 23, 0xb1c4a0)
        ctx.saveGState()
        ctx.setBlendMode(.softLight)
        glow(ctx, at: CGPoint(x: centerX, y: appY + 60), radius: 320, gold, 0.65)
        ctx.restoreGState()

        caption("Drag \(volume) to Applications", centeredAt: CGPoint(x: centerX, y: appY + 116))

        NSGraphicsContext.current = nil
        guard let image = ctx.makeImage() else {
            throw Failure("failed to render the \(scale)x background")
        }
        return image
    }

    func writeBackground(to url: URL) throws {
        guard let output = CGImageDestinationCreateWithURL(url as CFURL, UTType.tiff.identifier as CFString, 2, nil)
        else { throw Failure("cannot create background at \(url.path)") }
        for scale in [1, 2] {
            let options: [CFString: Any] = [
                kCGImagePropertyDPIWidth: 72 * scale,
                kCGImagePropertyDPIHeight: 72 * scale,
                kCGImagePropertyTIFFDictionary: [kCGImagePropertyTIFFCompression: 5], // LZW
            ]
            CGImageDestinationAddImage(output, try render(scale: CGFloat(scale)), options as CFDictionary)
        }
        guard CGImageDestinationFinalize(output) else { throw Failure("failed to write background TIFF") }
    }
}

// Badge macOS's removable drive with Bruk's app icon.
func writeVolumeIcon(appIconURL: URL, to outputURL: URL) throws {
    let override = ProcessInfo.processInfo.environment["DMG_BASE_DISK_ICNS"] ?? ""
    let systemIcon = "/System/Library/Extensions/IOStorageFamily.kext/Contents/Resources/Removable.icns"
    let baseURL = URL(fileURLWithPath: override.isEmpty ? systemIcon : override)
    guard let baseImage = NSImage(contentsOf: baseURL),
          let appImage = NSImage(contentsOf: appIconURL) else {
        throw Failure("failed to load base disk icon or app icon")
    }

    let canvasSize = 1024
    var baseRect = NSRect(x: 0, y: 0, width: canvasSize, height: canvasSize)
    guard let baseCG = baseImage.cgImage(forProposedRect: &baseRect, context: nil, hints: nil),
          let appCG = appImage.cgImage(forProposedRect: &baseRect, context: nil, hints: nil) else {
        throw Failure("failed to decode CGImage")
    }

    let bytesPerPixel = 4
    let bytesPerRow = canvasSize * bytesPerPixel

    guard let ctx = CGContext(
        data: nil,
        width: canvasSize,
        height: canvasSize,
        bitsPerComponent: 8,
        bytesPerRow: bytesPerRow,
        space: srgb,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else {
        throw Failure("failed to create CGContext")
    }

    guard let pixels = ctx.data?.assumingMemoryBound(to: UInt8.self) else {
        throw Failure("failed to access disk icon pixels")
    }
    ctx.interpolationQuality = .high
    ctx.draw(baseCG, in: CGRect(x: 0, y: 0, width: canvasSize, height: canvasSize))

    // Seamlessly remove the built-in downward arrow on Removable.icns by linearly
    // interpolating between untouched drive surface rows above (y=256) and below
    // (y=668) the arrow across the flat center of the drive face (top-down coords).
    let topRefY = 256
    let botRefY = 668
    let patchMinX = 250
    let patchMaxX = 774

    for x in patchMinX...patchMaxX {
        let topOffset = topRefY * bytesPerRow + x * bytesPerPixel
        let botOffset = botRefY * bytesPerRow + x * bytesPerPixel
        for y in (topRefY + 1)..<botRefY {
            let t = Double(y - topRefY) / Double(botRefY - topRefY)
            let dst = y * bytesPerRow + x * bytesPerPixel
            for c in 0..<4 {
                let v0 = Double(pixels[topOffset + c])
                let v1 = Double(pixels[botOffset + c])
                pixels[dst + c] = UInt8((v0 * (1.0 - t) + v1 * t).rounded())
            }
        }
    }

    // Composite the app icon centered on the drive's top face (y=80..836 top-down -> center y=458).
    // In CoreGraphics bottom-up coordinates, centerY = 1024 - 458 = 566.
    let badgeSize: CGFloat = 530
    let badgeRect = CGRect(
        x: (CGFloat(canvasSize) - badgeSize) / 2.0,
        y: 566.0 - badgeSize / 2.0,
        width: badgeSize,
        height: badgeSize
    )

    ctx.saveGState()
    ctx.setShadow(
        offset: CGSize(width: 0, height: -10),
        blur: 18,
        color: CGColor(colorSpace: srgb, components: [0, 0, 0, 0.22])
    )
    ctx.draw(appCG, in: badgeRect)
    ctx.restoreGState()

    guard let compositedCG = ctx.makeImage() else {
        throw Failure("failed to finalize composited image")
    }

    func renderPNG(size px: Int) throws -> Data {
        guard let scaledCtx = CGContext(
            data: nil,
            width: px,
            height: px,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: srgb,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else {
            throw Failure("failed to create \(px)x\(px) CGContext")
        }
        scaledCtx.interpolationQuality = .high
        scaledCtx.draw(compositedCG, in: CGRect(x: 0, y: 0, width: px, height: px))
        guard let scaledImage = scaledCtx.makeImage() else {
            throw Failure("failed to render \(px)x\(px) image")
        }
        let pngData = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(
            pngData,
            UTType.png.identifier as CFString,
            1,
            nil
        ) else {
            throw Failure("failed to create PNG destination for \(px)x\(px)")
        }
        CGImageDestinationAddImage(dest, scaledImage, nil)
        guard CGImageDestinationFinalize(dest) else {
            throw Failure("failed to finalize PNG for \(px)x\(px)")
        }
        return pngData as Data
    }

    // Standard macOS PNG-in-ICNS OSType chunks (16x16 through 512x512@2x).
    let chunks: [(String, Int)] = [
        ("icp4", 16),
        ("ic11", 32),
        ("icp5", 32),
        ("ic12", 64),
        ("ic07", 128),
        ("ic13", 256),
        ("ic08", 256),
        ("ic14", 512),
        ("ic09", 512),
        ("ic10", 1024),
    ]

    var pngCache: [Int: Data] = [:]
    var body = Data()

    for (ostype, px) in chunks {
        let png = try pngCache[px] ?? renderPNG(size: px)
        pngCache[px] = png
        body.append(contentsOf: ostype.utf8)
        body.long(8 + png.count)
        body.append(png)
    }

    var icns = Data("icns".utf8)
    icns.long(8 + body.count)
    icns.append(body)

    try icns.write(to: outputURL, options: .atomic)
}

func stage(directory: URL, volume: String, appIcon: URL) throws {
    guard !volume.isEmpty, !volume.contains("/"), !volume.contains(":") else {
        throw Failure("expected a volume name")
    }
    let layout = Layout(volume: volume)
    let store = try layout.store()
    try writeVolumeIcon(appIconURL: appIcon, to: directory.appendingPathComponent(layout.volumeIcon))
    try layout.writeBackground(to: directory.appendingPathComponent(layout.background))
    try store.write(to: directory.appendingPathComponent(".DS_Store"), options: .atomic)
}

// The release runner cannot attach the volume to set Finder's custom-icon flag.
// Only handle a raw, unjournaled HFS+ volume with the catalog in its inline extents.
private extension Data {
    func uint16(_ offset: Int) -> Int {
        Int(self[offset]) << 8 | Int(self[offset + 1])
    }

    func uint32(_ offset: Int) -> Int {
        uint16(offset) << 16 | uint16(offset + 2)
    }
}

private struct Catalog {
    let image: FileHandle
    let extents: [Range<Int>]
    let size: Int

    static func read(_ file: FileHandle, at offset: Int, count: Int) throws -> Data {
        try file.seek(toOffset: UInt64(offset))
        guard let bytes = try file.read(upToCount: count), bytes.count == count else {
            throw Failure("the image ends inside its HFS+ volume")
        }
        return bytes
    }

    init(_ file: FileHandle) throws {
        image = file
        let length = try file.seekToEnd()
        let header = try Self.read(file, at: 1024, count: 512)
        guard header.uint16(0) == 0x482b, header.uint16(2) == 4 else {
            throw Failure("the image doesn't start with an HFS+ volume")
        }
        guard header.uint32(4) & 0x2000 == 0 else { throw Failure("the volume is journaled") }
        let blockSize = header.uint32(40)
        let blocks = header.uint32(44)
        // Both fields are UInt32. A power-of-two block size bounds their product to Int.max.
        guard blockSize >= 512, blockSize.nonzeroBitCount == 1, blocks > 0,
              length.isMultiple(of: 512), blocks * blockSize <= length else {
            throw Failure("invalid or truncated HFS+ volume")
        }

        // HFSPlusVolumeHeader.catalogFile: logical size, clump size, total blocks and eight extents.
        let catalogBlocks = header.uint32(284)
        let logicalSize = UInt64(header.uint32(272)) << 32 | UInt64(header.uint32(276))
        guard logicalSize >= 4096, logicalSize <= catalogBlocks * blockSize else {
            throw Failure("invalid catalog size")
        }
        size = Int(logicalSize)
        var spans: [Range<Int>] = []
        var remaining = catalogBlocks
        var ended = false
        for offset in stride(from: 288, to: 352, by: 8) {
            let start = header.uint32(offset)
            let count = header.uint32(offset + 4)
            if count == 0 {
                guard start == 0 else { throw Failure("invalid empty catalog extent") }
                ended = true
                continue
            }
            guard !ended, count <= remaining, start + count <= blocks, start * blockSize >= 1536 else {
                throw Failure("invalid catalog extent")
            }
            let span = (start * blockSize)..<((start + count) * blockSize)
            guard !spans.contains(where: { $0.overlaps(span) }) else {
                throw Failure("overlapping catalog extents")
            }
            spans.append(span)
            remaining -= count
        }
        guard remaining == 0 else { throw Failure("the catalog has more extents than its fork lists") }
        extents = spans
    }

    func offset(of node: Int, nodeSize: Int) throws -> Int {
        var offset = node * nodeSize
        for span in extents {
            if offset < span.count {
                guard offset + nodeSize <= span.count else { throw Failure("catalog node spans two extents") }
                return span.lowerBound + offset
            }
            offset -= span.count
        }
        throw Failure("catalog node outside the catalog")
    }

    func setCustomIcon() throws {
        let tree = try Self.read(image, at: offset(of: 0, nodeSize: 512), count: 512)
        let nodeSize = tree.uint16(32)
        let nodes = tree.uint32(36)
        guard tree[8] == 1, tree[9] == 0, tree.uint16(10) == 3, tree.uint16(14) > 0,
              nodeSize >= 4096, nodeSize.nonzeroBitCount == 1, nodes * nodeSize == size,
              nodes > 1, (1..<nodes).contains(tree.uint32(16)) else {
            throw Failure("invalid catalog header")
        }
        var number = tree.uint32(24)
        var previous = 0
        var seen = Set<Int>()
        var records = 0
        var root: (offset: Int, flags: UInt8)?
        // Check the entire leaf chain and its record boundaries before changing any bytes.
        while number != 0 {
            guard number < nodes, seen.insert(number).inserted else {
                throw Failure("invalid catalog leaf link")
            }
            let base = try offset(of: number, nodeSize: nodeSize)
            let node = try Self.read(image, at: base, count: nodeSize)
            let count = node.uint16(10)
            let table = nodeSize - 2 * (count + 1)
            guard node[8] == 0xff, node[9] == 1, node.uint32(4) == previous,
                  count > 0, table >= 14, node.uint16(nodeSize - 2) == 14 else {
                throw Failure("invalid catalog leaf")
            }
            // Record offsets are stored backwards, followed by the start of free space.
            for index in 0..<count {
                let entry = nodeSize - 2 * (index + 1)
                let start = node.uint16(entry)
                let end = node.uint16(entry - 2)
                guard start >= 14, end <= table, start + 10 <= end, start.isMultiple(of: 2) else {
                    throw Failure("invalid catalog record offset")
                }
                let keySize = node.uint16(start)
                let data = start + 2 + keySize
                guard keySize <= 516, keySize == 6 + 2 * node.uint16(start + 6), data + 2 <= end else {
                    throw Failure("invalid catalog key")
                }
                switch node.uint16(data) {
                case 1: // HFSPlusCatalogFolder
                    guard data + 88 == end else { throw Failure("invalid folder record") }
                    if node.uint32(data + 8) == 2 {
                        guard node.uint32(start + 2) == 1, root == nil else {
                            throw Failure("invalid root folder record")
                        }
                        // FolderInfo starts at byte 48. Finder flags are eight bytes into it.
                        root = (base + data + 56, node[data + 56])
                    }
                case 2:
                    guard data + 248 == end else { throw Failure("invalid file record") }
                case 3, 4:
                    guard data + 10 <= end, data + 10 + 2 * node.uint16(data + 8) <= end else {
                        throw Failure("invalid thread record")
                    }
                default:
                    throw Failure("unknown catalog record")
                }
            }
            records += count
            previous = number
            number = node.uint32(0)
        }
        guard previous == tree.uint32(28), records == tree.uint32(20) else {
            throw Failure("incomplete catalog leaf chain")
        }
        guard let root else { throw Failure("the catalog has no record of the root folder") }
        // kHasCustomIcon (0x0400) changes just the high byte of the big-endian Finder flags.
        if root.flags & 0x04 == 0 {
            try image.seek(toOffset: UInt64(root.offset))
            try image.write(contentsOf: Data([root.flags | 0x04]))
        }
    }
}

func setVolumeIconFlag(_ path: URL) throws {
    let image = try FileHandle(forUpdating: path)
    defer { try? image.close() }
    try Catalog(image).setCustomIcon()
}

do {
    let args = CommandLine.arguments
    if args.count == 5, args[1] == "stage" {
        try stage(directory: URL(fileURLWithPath: args[2]), volume: args[3], appIcon: URL(fileURLWithPath: args[4]))
    } else if args.count == 3, args[1] == "set-icon-flag" {
        try setVolumeIconFlag(URL(fileURLWithPath: args[2]))
    } else {
        throw Failure("usage: dmg stage DIRECTORY VOLUME_NAME APP_ICON | set-icon-flag IMAGE")
    }
} catch {
    fputs("error: \(error)\n", stderr)
    exit(1)
}
