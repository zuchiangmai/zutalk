import AppKit

let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
let assets = root.appendingPathComponent("app/icons")
let dock = assets.appendingPathComponent("icon.svg")
let template = root.appendingPathComponent("ui/src/ds/zutalk.svg")
let iconset = FileManager.default.temporaryDirectory.appendingPathComponent("\(UUID()).iconset")

enum IconError: Error {
    case invalidSource(URL)
    case renderFailed(Int)
    case iconutilFailed(Int32)
}

func smallIcon() throws -> NSImage {
    let art = try XMLDocument(contentsOf: dock)
    let mark = try XMLDocument(contentsOf: template)
    guard let path = try mark.nodes(forXPath: "//*[@fill-rule='evenodd']/@d").first?.stringValue else {
        throw IconError.invalidSource(template)
    }
    guard let shape = try art.nodes(forXPath: "//*[@id='voice']/@d").first,
          let relief = try art.nodes(forXPath: "//*[@id='relief']").first,
          let position = try art.nodes(forXPath: "//*[@id='mark']/@transform").first else {
        throw IconError.invalidSource(dock)
    }
    shape.stringValue = path
    relief.detach()
    position.stringValue = "translate(182 182) scale(6.6)"
    guard let image = NSImage(data: art.xmlData) else { throw IconError.invalidSource(dock) }
    return image
}

func png(_ image: NSImage, pixels: Int, shadow: Bool = true) throws -> Data {
    guard let buffer = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels,
        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
        bytesPerRow: 0, bitsPerPixel: 0),
        let context = NSGraphicsContext(bitmapImageRep: buffer) else { throw IconError.renderFailed(pixels) }
    NSGraphicsContext.saveGraphicsState()
    defer { NSGraphicsContext.restoreGraphicsState() }
    NSGraphicsContext.current = context
    let scale = CGFloat(pixels) / 1024
    if shadow {
        context.cgContext.setShadow(offset: CGSize(width: 0, height: -12 * scale), blur: 27 * scale,
            color: NSColor(white: 0, alpha: 0.28).cgColor)
    }
    context.cgContext.beginTransparencyLayer(auxiliaryInfo: nil)
    image.draw(in: NSRect(x: 0, y: 0, width: pixels, height: pixels))
    context.cgContext.endTransparencyLayer()
    guard let data = buffer.representation(using: .png, properties: [:]) else { throw IconError.renderFailed(pixels) }
    return data
}

func windowsIcon(_ frames: [(pixels: Int, data: Data)]) -> Data {
    var header = Data([0, 0, 1, 0, UInt8(frames.count), 0])
    var payload = Data()
    let directoryBytes = header.count + 16 * frames.count
    for frame in frames {
        let size = UInt8(frame.pixels == 256 ? 0 : frame.pixels)
        header.append(contentsOf: [size, size, 0, 0, 1, 0, 32, 0])
        for value in [frame.data.count, directoryBytes + payload.count] {
            withUnsafeBytes(of: UInt32(value).littleEndian) { header.append(contentsOf: $0) }
        }
        payload.append(frame.data)
    }
    return header + payload
}

guard let full = NSImage(contentsOf: dock) else { throw IconError.invalidSource(dock) }
guard let mono = NSImage(contentsOf: template) else { throw IconError.invalidSource(template) }
let small = try smallIcon()
try FileManager.default.createDirectory(at: iconset, withIntermediateDirectories: false)
let names = [32: "32x32", 64: "64x64", 128: "128x128", 256: "128x128@2x", 512: "icon"]
var frames: [(pixels: Int, data: Data)] = []
for pixels in [32, 16, 24, 48, 64, 128, 256, 512, 1024] {
    let data = try png(pixels <= 48 ? small : full, pixels: pixels)
    if let name = names[pixels] { try data.write(to: assets.appendingPathComponent("\(name).png")) }
    if pixels <= 256 { frames.append((pixels, data)) }
    for points in [16, 32, 128, 256, 512] where pixels == points || pixels == points * 2 {
        let suffix = pixels == points ? "" : "@2x"
        try data.write(to: iconset.appendingPathComponent("icon_\(points)x\(points)\(suffix).png"))
    }
}
try windowsIcon(frames).write(to: assets.appendingPathComponent("icon.ico"))
let utility = try Process.run(URL(fileURLWithPath: "/usr/bin/iconutil"),
    arguments: ["-c", "icns", iconset.path, "-o", assets.appendingPathComponent("icon.icns").path])
utility.waitUntilExit()
try FileManager.default.removeItem(at: iconset)
guard utility.terminationStatus == 0 else { throw IconError.iconutilFailed(utility.terminationStatus) }

for pixels in [16, 22] {
    let data = try png(mono, pixels: pixels, shadow: false)
    try data.write(to: assets.appendingPathComponent("ZuTalk\(pixels)Template.png"))
}
