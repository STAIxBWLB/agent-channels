import Foundation
import CoreGraphics
import CoreText

let fontFile = URL(fileURLWithPath: CommandLine.arguments[1]) as CFURL
let output = URL(fileURLWithPath: "quartz.pdf") as CFURL
let descriptor = CTFontManagerCreateFontDescriptorsFromURL(fontFile) as! [CTFontDescriptor]
let font = CTFontCreateWithFontDescriptor(descriptor[0], 18, nil)
var bounds = CGRect(x: 0, y: 0, width: 300, height: 240)
let pdf = CGContext(output, mediaBox: &bounds, [kCGPDFContextAuthor: "PRIVATE_MARKER"] as CFDictionary)!
pdf.beginPDFPage(nil)
pdf.textPosition = CGPoint(x: 20, y: 150)
let text = NSAttributedString(string: "합성 문서", attributes: [.init(kCTFontAttributeName as String): font])
CTLineDraw(CTLineCreateWithAttributedString(text), pdf)
pdf.setFillColor(red: 0.3, green: 0.4, blue: 0.5, alpha: 0.5)
pdf.fill(CGRect(x: 20, y: 50, width: 150, height: 10))
pdf.endPDFPage()
pdf.closePDF()
