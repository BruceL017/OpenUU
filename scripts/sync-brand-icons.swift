#!/usr/bin/env swift
import AppKit
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

let fm = FileManager.default
let scriptURL = URL(fileURLWithPath: CommandLine.arguments[0]).standardizedFileURL
let rootDir = scriptURL.deletingLastPathComponent().deletingLastPathComponent()

func loadCGImage(at url: URL) -> CGImage {
    guard let src = CGImageSourceCreateWithURL(url as CFURL, nil),
          let img = CGImageSourceCreateImageAtIndex(src, 0, nil) else {
        fputs("ERROR: Failed to load image at \(url.path)\n", stderr)
        exit(1)
    }
    return img
}

let srcAppIconURL = rootDir.appendingPathComponent("apps/macos/Resources/AppIcon.png")
let srcBrandMarkURL = rootDir.appendingPathComponent("apps/macos/Resources/BrandMark.png")
let srcAppIcon = loadCGImage(at: srcAppIconURL)
let srcBrandMark = loadCGImage(at: srcBrandMarkURL)

print("Loaded AppIcon.png:   \(srcAppIcon.width)x\(srcAppIcon.height)")
print("Loaded BrandMark.png: \(srcBrandMark.width)x\(srcBrandMark.height)")

func cropImage(_ image: CGImage, insetMin: CGFloat, insetMax: CGFloat) -> CGImage {
    let scaleX = CGFloat(image.width) / 1024.0
    let scaleY = CGFloat(image.height) / 1024.0
    let x = (insetMin * scaleX).rounded()
    let y = (insetMin * scaleY).rounded()
    let w = ((insetMax - insetMin) * scaleX).rounded()
    let h = ((insetMax - insetMin) * scaleY).rounded()
    let rect = CGRect(x: x, y: y, width: w, height: h)
    guard let cropped = image.cropping(to: rect) else {
        fputs("ERROR: Failed to crop image to \(rect)\n", stderr)
        exit(1)
    }
    return cropped
}

func pngData(from image: CGImage) -> Data {
    let data = NSMutableData()
    guard let dest = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil) else {
        fputs("ERROR: Failed to create in-memory PNG destination\n", stderr)
        exit(1)
    }
    CGImageDestinationAddImage(dest, image, nil)
    if !CGImageDestinationFinalize(dest) {
        fputs("ERROR: Failed to finalize in-memory PNG\n", stderr)
        exit(1)
    }
    return data as Data
}

func savePNG(_ image: CGImage, to url: URL) {
    let dir = url.deletingLastPathComponent()
    try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
    guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil) else {
        fputs("ERROR: Failed to create PNG destination at \(url.path)\n", stderr)
        exit(1)
    }
    CGImageDestinationAddImage(dest, image, nil)
    if !CGImageDestinationFinalize(dest) {
        fputs("ERROR: Failed to finalize PNG at \(url.path)\n", stderr)
        exit(1)
    }
    print("  -> Wrote \(url.path) (\(image.width)x\(image.height))")
}

func renderRGBA(size: Int, draw: (CGContext, CGRect) -> Void) -> CGImage {
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    let bitmapInfo = CGImageAlphaInfo.premultipliedLast.rawValue
    guard let ctx = CGContext(
        data: nil,
        width: size,
        height: size,
        bitsPerComponent: 8,
        bytesPerRow: 0,
        space: colorSpace,
        bitmapInfo: bitmapInfo
    ) else {
        fputs("ERROR: Failed to allocate RGBA CGContext (\(size)x\(size))\n", stderr)
        exit(1)
    }
    ctx.interpolationQuality = .high
    ctx.setAllowsAntialiasing(true)
    ctx.setShouldAntialias(true)
    let rect = CGRect(x: 0, y: 0, width: size, height: size)
    draw(ctx, rect)
    guard let out = ctx.makeImage() else {
        fputs("ERROR: Failed to make CGImage from RGBA context\n", stderr)
        exit(1)
    }
    return out
}

func renderOpaqueRGB(size: Int, draw: (CGContext, CGRect) -> Void) -> CGImage {
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    let bitmapInfo = CGImageAlphaInfo.noneSkipLast.rawValue
    guard let ctx = CGContext(
        data: nil,
        width: size,
        height: size,
        bitsPerComponent: 8,
        bytesPerRow: 0,
        space: colorSpace,
        bitmapInfo: bitmapInfo
    ) else {
        fputs("ERROR: Failed to allocate opaque RGB CGContext (\(size)x\(size))\n", stderr)
        exit(1)
    }
    ctx.interpolationQuality = .high
    ctx.setAllowsAntialiasing(true)
    ctx.setShouldAntialias(true)
    let rect = CGRect(x: 0, y: 0, width: size, height: size)
    draw(ctx, rect)
    guard let out = ctx.makeImage() else {
        fputs("ERROR: Failed to make opaque CGImage\n", stderr)
        exit(1)
    }
    return out
}

func drawWhitePlateBackdrop(in ctx: CGContext, rect: CGRect) {
    let cs = CGColorSpaceCreateDeviceRGB()
    let center = CGPoint(x: rect.midX, y: rect.midY)

    let plateCols = [
        CGColor(colorSpace: cs, components: [1.0, 1.0, 1.0, 1.0])!,
        CGColor(colorSpace: cs, components: [250.0/255.0, 252.0/255.0, 255.0/255.0, 1.0])!,
        CGColor(colorSpace: cs, components: [240.0/255.0, 245.0/255.0, 251.0/255.0, 1.0])!,
    ] as CFArray
    if let plateGrad = CGGradient(colorsSpace: cs, colors: plateCols, locations: [0.0, 0.65, 1.0]) {
        ctx.drawLinearGradient(
            plateGrad,
            start: CGPoint(x: center.x, y: rect.maxY),
            end: CGPoint(x: center.x, y: rect.minY),
            options: [.drawsBeforeStartLocation, .drawsAfterEndLocation]
        )
    }

    let glowCols = [
        CGColor(colorSpace: cs, components: [56.0/255.0, 189.0/255.0, 248.0/255.0, 0.08])!,
        CGColor(colorSpace: cs, components: [56.0/255.0, 189.0/255.0, 248.0/255.0, 0.0])!,
    ] as CFArray
    if let glowGrad = CGGradient(colorsSpace: cs, colors: glowCols, locations: [0.0, 1.0]) {
        ctx.drawRadialGradient(
            glowGrad,
            startCenter: center,
            startRadius: 0,
            endCenter: center,
            endRadius: max(rect.width, rect.height) * 0.46,
            options: [.drawsBeforeStartLocation, .drawsAfterEndLocation]
        )
    }
}

func runProcess(_ executable: String, _ arguments: [String]) -> Int32 {
    let proc = Process()
    proc.executableURL = URL(fileURLWithPath: executable)
    proc.arguments = arguments
    try? proc.run()
    proc.waitUntilExit()
    return proc.terminationStatus
}

// Cropped 824x824 squircle body from AppIcon.png (matches macOS IconCompositor.swift)
let squircleCrop = cropImage(srcAppIcon, insetMin: 100, insetMax: 924)
// Slightly looser crop (92..932) for standalone launcher icons so soft outer shadow stays intact on white surfaces
let shadowedSquircleCrop = cropImage(srcAppIcon, insetMin: 92, insetMax: 932)

// =========================================================================
// 1. macOS AppIcon.icns (multi-resolution from AppIcon.png)
// =========================================================================
print("\n[macOS] Regenerating AppIcon.icns...")
let tempIconset = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("OpenUU-\(UUID().uuidString).iconset")
try? fm.createDirectory(at: tempIconset, withIntermediateDirectories: true)
let iconsetSpecs: [(String, Int)] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
]
for (name, px) in iconsetSpecs {
    let img = renderRGBA(size: px) { ctx, rect in
        ctx.clear(rect)
        ctx.draw(srcAppIcon, in: rect)
    }
    let outURL = tempIconset.appendingPathComponent(name)
    guard let dest = CGImageDestinationCreateWithURL(outURL as CFURL, UTType.png.identifier as CFString, 1, nil) else { exit(1) }
    CGImageDestinationAddImage(dest, img, nil)
    CGImageDestinationFinalize(dest)
}
let icnsURL = rootDir.appendingPathComponent("apps/macos/Resources/AppIcon.icns")
if runProcess("/usr/bin/iconutil", ["-c", "icns", tempIconset.path, "-o", icnsURL.path]) == 0 {
    print("  -> Wrote \(icnsURL.path)")
} else {
    fputs("WARNING: iconutil failed to generate \(icnsURL.path)\n", stderr)
}
try? fm.removeItem(at: tempIconset)

// =========================================================================
// 2. ANDROID ASSETS
// =========================================================================
print("\n[Android] Syncing brand & launcher icons...")
let androidResDir = rootDir.appendingPathComponent("apps/android/app/src/main/res")

let wrongEyeForeground = androidResDir.appendingPathComponent("drawable/ic_launcher_foreground.xml")
if fm.fileExists(atPath: wrongEyeForeground.path) {
    try fm.removeItem(at: wrongEyeForeground)
    print("  -> Removed wrong eye vector: \(wrongEyeForeground.path)")
}

let androidBgXML = """
<?xml version="1.0" encoding="utf-8"?>
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="108dp"
    android:height="108dp"
    android:viewportWidth="108"
    android:viewportHeight="108">
    <path
        android:fillColor="#FFFFFFFF"
        android:pathData="M0,0h108v108h-108z" />
</vector>
"""
let androidBgURL = androidResDir.appendingPathComponent("drawable/ic_launcher_background.xml")
try? fm.createDirectory(at: androidBgURL.deletingLastPathComponent(), withIntermediateDirectories: true)
try androidBgXML.write(to: androidBgURL, atomically: true, encoding: .utf8)
print("  -> Updated \(androidBgURL.path) (#FFFFFFFF)")

// 2a. Adaptive launcher foreground (432x432 xxxhdpi):
// Pure chameleon BrandMark centered at 276x276 inside 66% (285px) safe zone with subtle depth shadow
let adaptiveSize = 432
let artBox: CGFloat = 276
let artOffset = (CGFloat(adaptiveSize) - artBox) / 2.0
let adaptiveFg = renderRGBA(size: adaptiveSize) { ctx, rect in
    ctx.clear(rect)
    ctx.saveGState()
    ctx.setShadow(
        offset: CGSize(width: 0, height: -3),
        blur: 8,
        color: CGColor(colorSpace: CGColorSpaceCreateDeviceRGB(), components: [12.0/255.0, 58.0/255.0, 108.0/255.0, 0.18])
    )
    ctx.draw(srcBrandMark, in: CGRect(x: artOffset + 1.5, y: artOffset, width: artBox, height: artBox))
    ctx.restoreGState()
}
savePNG(adaptiveFg, to: androidResDir.appendingPathComponent("drawable-xxxhdpi/ic_launcher_foreground.png"))

// 2b. Legacy & round launcher mipmaps (mdpi..xxxhdpi)
let mipmapSpecs: [(String, Int)] = [
    ("mipmap-mdpi", 48),
    ("mipmap-hdpi", 72),
    ("mipmap-xhdpi", 96),
    ("mipmap-xxhdpi", 144),
    ("mipmap-xxxhdpi", 192),
]

for (folder, px) in mipmapSpecs {
    let legacyIcon = renderRGBA(size: px) { ctx, rect in
        ctx.clear(rect)
        ctx.draw(shadowedSquircleCrop, in: rect)
    }
    savePNG(legacyIcon, to: androidResDir.appendingPathComponent("\(folder)/ic_launcher.png"))

    let roundIcon = renderRGBA(size: px) { ctx, rect in
        ctx.clear(rect)
        let cs = CGColorSpaceCreateDeviceRGB()
        let insetRect = rect.insetBy(dx: 1.0, dy: 1.0)
        ctx.saveGState()
        ctx.addEllipse(in: insetRect)
        ctx.clip()
        drawWhitePlateBackdrop(in: ctx, rect: insetRect)
        let box = insetRect.width * 0.80
        let inset = (rect.width - box) / 2.0
        ctx.saveGState()
        ctx.setShadow(
            offset: CGSize(width: 0, height: -max(1.0, rect.height * 0.012)),
            blur: max(2.0, rect.height * 0.03),
            color: CGColor(colorSpace: cs, components: [12.0/255.0, 58.0/255.0, 108.0/255.0, 0.18])
        )
        ctx.draw(srcBrandMark, in: CGRect(x: inset + rect.width * 0.005, y: inset, width: box, height: box))
        ctx.restoreGState()
        ctx.setStrokeColor(CGColor(colorSpace: cs, components: [15.0/255.0, 23.0/255.0, 42.0/255.0, 0.10])!)
        ctx.setLineWidth(max(1.0, rect.width * 0.012))
        ctx.strokeEllipse(in: insetRect.insetBy(dx: 0.5, dy: 0.5))
        ctx.restoreGState()
    }
    savePNG(roundIcon, to: androidResDir.appendingPathComponent("\(folder)/ic_launcher_round.png"))
}

// 2c. In-app Android brand icon (256x256 transparent pure chameleon BrandMark)
let androidBrandIcon = renderRGBA(size: 256) { ctx, rect in
    ctx.clear(rect)
    ctx.draw(srcBrandMark, in: rect)
}
savePNG(androidBrandIcon, to: androidResDir.appendingPathComponent("drawable-nodpi/openuu_brand_icon.png"))

// =========================================================================
// 3. iOS ASSETS
// =========================================================================
print("\n[iOS] Syncing brand & app icons...")
let iosAssetsDir = rootDir.appendingPathComponent("apps/ios/Resources/Assets.xcassets")

// 3a. iOS AppIcon (1024x1024 opaque full-bleed porcelain white + pure chameleon BrandMark)
let iosAppIcon = renderOpaqueRGB(size: 1024) { ctx, rect in
    drawWhitePlateBackdrop(in: ctx, rect: rect)
    let box: CGFloat = 860
    let offset = (1024.0 - box) / 2.0
    ctx.saveGState()
    ctx.setShadow(
        offset: CGSize(width: 0, height: -9),
        blur: 22,
        color: CGColor(colorSpace: CGColorSpaceCreateDeviceRGB(), components: [12.0/255.0, 58.0/255.0, 108.0/255.0, 0.20])
    )
    ctx.draw(srcBrandMark, in: CGRect(x: offset + 4.0, y: offset, width: box, height: box))
    ctx.restoreGState()
}
savePNG(iosAppIcon, to: iosAssetsDir.appendingPathComponent("AppIcon.appiconset/AppIcon.png"))

// 3b. iOS in-app BrandIcon.imageset (256x256 transparent pure chameleon BrandMark)
let iosBrandDir = iosAssetsDir.appendingPathComponent("BrandIcon.imageset")
try? fm.createDirectory(at: iosBrandDir, withIntermediateDirectories: true)

let iosBrandIcon = renderRGBA(size: 256) { ctx, rect in
    ctx.clear(rect)
    ctx.draw(srcBrandMark, in: rect)
}
savePNG(iosBrandIcon, to: iosBrandDir.appendingPathComponent("BrandIcon.png"))

let brandContentsJSON = """
{
  "images" : [
    {
      "filename" : "BrandIcon.png",
      "idiom" : "universal"
    }
  ],
  "info" : {
    "author" : "xcode",
    "version" : 1
  }
}
"""
try brandContentsJSON.write(
    to: iosBrandDir.appendingPathComponent("Contents.json"),
    atomically: true,
    encoding: .utf8
)
print("  -> Wrote \(iosBrandDir.appendingPathComponent("Contents.json").path)")

// =========================================================================
// 4. WINDOWS ASSETS (White squircle AppIcon.png + multi-size white squircle AppIcon.ico)
// =========================================================================
print("\n[Windows] Syncing brand & desktop icons...")
let winResDir = rootDir.appendingPathComponent("apps/windows/OpenUUApp/Resources")

let winBadgePNG = renderRGBA(size: 256) { ctx, rect in
    ctx.clear(rect)
    ctx.draw(squircleCrop, in: rect)
}
savePNG(winBadgePNG, to: winResDir.appendingPathComponent("AppIcon.png"))

let icoSizes = [16, 24, 32, 48, 64, 128, 256]
var icoPayloads: [Data] = []
for sz in icoSizes {
    let img = renderRGBA(size: sz) { ctx, rect in
        ctx.clear(rect)
        ctx.draw(squircleCrop, in: rect)
    }
    icoPayloads.append(pngData(from: img))
}

var icoData = Data()
func appendLE16(_ v: UInt16) {
    var le = v.littleEndian
    icoData.append(Data(bytes: &le, count: 2))
}
func appendLE32(_ v: UInt32) {
    var le = v.littleEndian
    icoData.append(Data(bytes: &le, count: 4))
}
appendLE16(0) // Reserved
appendLE16(1) // ICO type
appendLE16(UInt16(icoSizes.count))
var offset = UInt32(6 + 16 * icoSizes.count)
for (i, sz) in icoSizes.enumerated() {
    let bytes = icoPayloads[i]
    let dim: UInt8 = sz >= 256 ? 0 : UInt8(sz)
    icoData.append(dim)
    icoData.append(dim)
    icoData.append(0)
    icoData.append(0)
    appendLE16(1)
    appendLE16(32)
    appendLE32(UInt32(bytes.count))
    appendLE32(offset)
    offset += UInt32(bytes.count)
}
for bytes in icoPayloads {
    icoData.append(bytes)
}
let winIcoURL = winResDir.appendingPathComponent("AppIcon.ico")
try icoData.write(to: winIcoURL)
print("  -> Wrote \(winIcoURL.path) (\(icoData.count) bytes, white squircle + chameleon)")

// =========================================================================
// 5. WEB ASSETS (deploy/cloudflare-worker/public)
// =========================================================================
print("\n[Web] Syncing website favicon, transparent logo, and app-icon...")
let webPublicDir = rootDir.appendingPathComponent("deploy/cloudflare-worker/public")
let webAssetsDir = webPublicDir.appendingPathComponent("assets")

// 5a. favicon.png (64x64 transparent pure chameleon BrandMark)
let favicon = renderRGBA(size: 64) { ctx, rect in
    ctx.clear(rect)
    ctx.draw(srcBrandMark, in: rect)
}
savePNG(favicon, to: webPublicDir.appendingPathComponent("favicon.png"))

// 5a-ico. favicon.ico (multi-size 16x16, 32x32, 48x48 uncompressed 32-bit BGRA DIB ICO for universal browser/crawler support)
func renderFaviconDIB(size: Int, image: CGImage) -> Data {
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    var rgba = [UInt8](repeating: 0, count: size * size * 4)
    rgba.withUnsafeMutableBytes { buf in
        guard let ctx = CGContext(
            data: buf.baseAddress,
            width: size,
            height: size,
            bitsPerComponent: 8,
            bytesPerRow: size * 4,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else {
            fputs("ERROR: Failed to allocate favicon DIB CGContext (\(size)x\(size))\n", stderr)
            exit(1)
        }
        ctx.interpolationQuality = .high
        ctx.setAllowsAntialiasing(true)
        ctx.setShouldAntialias(true)
        let rect = CGRect(x: 0, y: 0, width: size, height: size)
        ctx.clear(rect)
        ctx.draw(image, in: rect)
    }

    let xorSize = size * size * 4
    let andRowStride = ((size + 31) / 32) * 4
    let andSize = andRowStride * size
    var dib = Data(capacity: 40 + xorSize + andSize)
    func putU16(_ v: UInt16) { var le = v.littleEndian; dib.append(Data(bytes: &le, count: 2)) }
    func putU32(_ v: UInt32) { var le = v.littleEndian; dib.append(Data(bytes: &le, count: 4)) }
    func putI32(_ v: Int32)  { var le = v.littleEndian; dib.append(Data(bytes: &le, count: 4)) }

    // BITMAPINFOHEADER (40 bytes); biHeight is doubled for XOR + AND masks in ICO format
    putU32(40)
    putI32(Int32(size))
    putI32(Int32(size * 2))
    putU16(1)
    putU16(32)
    putU32(0)
    putU32(UInt32(xorSize + andSize))
    putI32(0)
    putI32(0)
    putU32(0)
    putU32(0)

    // Bottom-up 32-bit BGRA straight-alpha XOR bitmap
    for row in stride(from: size - 1, through: 0, by: -1) {
        let rowBase = row * size * 4
        for col in 0..<size {
            let idx = rowBase + col * 4
            let rp = UInt32(rgba[idx])
            let gp = UInt32(rgba[idx + 1])
            let bp = UInt32(rgba[idx + 2])
            let a  = UInt32(rgba[idx + 3])
            if a == 0 {
                dib.append(contentsOf: [0, 0, 0, 0])
            } else if a == 255 {
                dib.append(contentsOf: [UInt8(bp), UInt8(gp), UInt8(rp), 255])
            } else {
                let r = UInt8(min(255, (rp * 255 + a / 2) / a))
                let g = UInt8(min(255, (gp * 255 + a / 2) / a))
                let b = UInt8(min(255, (bp * 255 + a / 2) / a))
                dib.append(contentsOf: [b, g, r, UInt8(a)])
            }
        }
    }

    // Bottom-up 1-bit AND transparency mask (DWORD-aligned rows)
    for row in stride(from: size - 1, through: 0, by: -1) {
        let rowBase = row * size * 4
        for byteIdx in 0..<andRowStride {
            var maskByte: UInt8 = 0
            for bit in 0..<8 {
                let col = byteIdx * 8 + bit
                if col < size {
                    let a = rgba[rowBase + col * 4 + 3]
                    if a == 0 {
                        maskByte |= (1 << (7 - bit))
                    }
                }
            }
            dib.append(maskByte)
        }
    }
    return dib
}

let webIcoSizes = [16, 32, 48]
let webIcoPayloads = webIcoSizes.map { renderFaviconDIB(size: $0, image: srcBrandMark) }
var webIcoData = Data()
func appendWebLE16(_ v: UInt16) { var le = v.littleEndian; webIcoData.append(Data(bytes: &le, count: 2)) }
func appendWebLE32(_ v: UInt32) { var le = v.littleEndian; webIcoData.append(Data(bytes: &le, count: 4)) }
appendWebLE16(0) // Reserved
appendWebLE16(1) // Type = ICO
appendWebLE16(UInt16(webIcoSizes.count))
var webIcoOffset = UInt32(6 + 16 * webIcoSizes.count)
for (i, sz) in webIcoSizes.enumerated() {
    let payload = webIcoPayloads[i]
    webIcoData.append(UInt8(sz))
    webIcoData.append(UInt8(sz))
    webIcoData.append(0)
    webIcoData.append(0)
    appendWebLE16(1)
    appendWebLE16(32)
    appendWebLE32(UInt32(payload.count))
    appendWebLE32(webIcoOffset)
    webIcoOffset += UInt32(payload.count)
}
for payload in webIcoPayloads {
    webIcoData.append(payload)
}
let webFaviconIcoURL = webPublicDir.appendingPathComponent("favicon.ico")
try webIcoData.write(to: webFaviconIcoURL)
print("  -> Wrote \(webFaviconIcoURL.path) (\(webIcoData.count) bytes, 16/32/48 multi-size ICO)")

// 5b. logo-192.png (apple-touch-icon -> opaque porcelain-white plate matching iOS AppIcon)
let appleTouchIcon = renderOpaqueRGB(size: 192) { ctx, rect in
    ctx.draw(iosAppIcon, in: rect)
}
savePNG(appleTouchIcon, to: webAssetsDir.appendingPathComponent("logo-192.png"))

// 5c. logo.webp (192x192 transparent BrandMark) & app-icon.webp (192x192 white squircle for Dock demo)
let cwebpPath = "/opt/homebrew/bin/cwebp"
if fm.isExecutableFile(atPath: cwebpPath) {
    let tmpDir = URL(fileURLWithPath: NSTemporaryDirectory())
    let tmpMarkPNG = tmpDir.appendingPathComponent("openuu-logo-\(UUID().uuidString).png")
    let tmpAppPNG = tmpDir.appendingPathComponent("openuu-appicon-\(UUID().uuidString).png")

    let webMark = renderRGBA(size: 192) { ctx, rect in
        ctx.clear(rect)
        ctx.draw(srcBrandMark, in: rect)
    }
    let webAppIcon = renderRGBA(size: 192) { ctx, rect in
        ctx.clear(rect)
        ctx.draw(squircleCrop, in: rect)
    }
    savePNG(webMark, to: tmpMarkPNG)
    savePNG(webAppIcon, to: tmpAppPNG)

    let logoWebpURL = webAssetsDir.appendingPathComponent("logo.webp")
    let appIconWebpURL = webAssetsDir.appendingPathComponent("app-icon.webp")
    if runProcess(cwebpPath, ["-quiet", "-lossless", tmpMarkPNG.path, "-o", logoWebpURL.path]) == 0 {
        print("  -> Wrote \(logoWebpURL.path) (192x192 transparent BrandMark)")
    }
    if runProcess(cwebpPath, ["-quiet", "-lossless", tmpAppPNG.path, "-o", appIconWebpURL.path]) == 0 {
        print("  -> Wrote \(appIconWebpURL.path) (192x192 white AppIcon squircle)")
    }
    try? fm.removeItem(at: tmpMarkPNG)
    try? fm.removeItem(at: tmpAppPNG)
} else {
    print("  -> Skipped .webp generation (cwebp not found)")
}

print("\nAll macOS, iOS, Android, Windows & Web brand icons synced successfully!")
