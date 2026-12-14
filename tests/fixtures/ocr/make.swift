// Draw known baselines directly. No OCR engine participates in the reference.
import CoreGraphics
import CoreText
import Foundation
import ImageIO

let root = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
var box = CGRect(x: 0, y: 0, width: 1000, height: 800)
let font = CTFontCreateWithName("Courier-Bold" as CFString, 48, nil)
func draw(_ ctx: CGContext, _ label: String, _ y: CGFloat) {
    let text = NSAttributedString(string: label, attributes: [
        NSAttributedString.Key(kCTFontAttributeName as String): font
    ])
    ctx.textPosition = CGPoint(x: 100, y: y)
    CTLineDraw(CTLineCreateWithAttributedString(text), ctx)
}
func png(_ image: CGImage, _ file: String) {
    let dst = CGImageDestinationCreateWithURL(root.appendingPathComponent(file) as CFURL,
                                              "public.png" as CFString, 1, nil)!
    CGImageDestinationAddImage(dst, image, nil)
    precondition(CGImageDestinationFinalize(dst))
}

let canvas = CGContext(data: nil, width: 1000, height: 800, bitsPerComponent: 8,
                       bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                       bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
canvas.setFillColor(gray: 1, alpha: 1)
canvas.fill(box)
canvas.setFillColor(gray: 0, alpha: 1)
draw(canvas, "SECRET PLAN", 600)
draw(canvas, "GREEN FIELD", 200)
let scan = canvas.makeImage()!
png(scan, "scan.png")
png(scan.cropping(to: CGRect(x: 0, y: 400, width: 1000, height: 400))!, "lower.png")

for name in ["text", "mixed"] {
    let url = root.appendingPathComponent(name + ".pdf")
    let pdf = CGContext(url as CFURL, mediaBox: &box, nil)!
    pdf.beginPDFPage(nil)
    draw(pdf, "HIDDEN TEXT", 600)
    pdf.endPDFPage()
    pdf.beginPDFPage(nil)
    if name == "text" {
        draw(pdf, "PAPER TRAIL", 200)
    } else {
        pdf.draw(scan, in: box)
    }
    pdf.endPDFPage()
    pdf.closePDF()
}

// Exercise column grouping and default confidence selection independently of
// the frozen text comparison. Strokes cross deliberately ambiguous glyphs.
canvas.setFillColor(gray: 1, alpha: 1)
canvas.fill(box)
canvas.setFillColor(gray: 0, alpha: 1)
draw(canvas, "ORANGE", 700)
canvas.saveGState()
canvas.translateBy(x: 500, y: 0)
draw(canvas, "YELLOW", 700)
canvas.restoreGState()
for n in 1...6 {
    let y = CGFloat(700 - n * 100)
    draw(canvas, "Q0Il1O8B  zS5g9", y)
    canvas.setFillColor(gray: 1, alpha: 1)
    canvas.fill(CGRect(x: 100, y: y + 7, width: 450, height: CGFloat(2 * n)))
    canvas.setFillColor(gray: 0, alpha: 1)
}
png(canvas.makeImage()!, "columns.png")
