// Draws an input-menu icon (a glyph, "あ" by default, on a rounded square) as a TIFF.
// Usage: swift scripts/make-icon.swift <out.tiff> [glyph]
import AppKit

let out = CommandLine.arguments[1]
let glyph = CommandLine.arguments.count > 2 ? CommandLine.arguments[2] : "あ"
let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 32, pixelsHigh: 32, bitsPerSample: 8,
                           samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                           colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
rep.size = NSSize(width: 16, height: 16)
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
NSColor.black.setFill()
NSBezierPath(roundedRect: NSRect(x: 0.5, y: 0.5, width: 15, height: 15), xRadius: 3, yRadius: 3).fill()
let attrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 11, weight: .semibold),
                                            .foregroundColor: NSColor.white]
let text = NSAttributedString(string: glyph, attributes: attrs)
let size = text.size()
text.draw(at: NSPoint(x: (16 - size.width) / 2, y: (16 - size.height) / 2))
NSGraphicsContext.restoreGraphicsState()
let image = NSImage(size: rep.size)
image.addRepresentation(rep)
try! image.tiffRepresentation!.write(to: URL(fileURLWithPath: out))
