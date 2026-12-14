import CoreGraphics
import Foundation
import ImageIO

let dirs = CommandLine.arguments.dropFirst().map { URL(fileURLWithPath: $0) }
func load(_ file: URL) -> CGImage {
    CGImageSourceCreateImageAtIndex(CGImageSourceCreateWithURL(file as CFURL, nil)!, 0, nil)!
}
func pixels(_ image: CGImage) -> Data {
    let ctx = CGContext(data: nil, width: image.width, height: image.height, bitsPerComponent: 8,
                        bytesPerRow: image.width, space: CGColorSpaceCreateDeviceGray(),
                        bitmapInfo: CGImageAlphaInfo.none.rawValue)!
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
    return Data(bytes: ctx.data!, count: image.width * image.height)
}
let lower = load(dirs[0].appendingPathComponent("lower.png"))
let clip = load(dirs[2].appendingPathComponent("crops/clip-p01.png"))
precondition(clip.width == 1000 && clip.height == 400 && pixels(clip) == pixels(lower))
let scan = load(dirs[0].appendingPathComponent("scan.png"))
let records = try String(contentsOf: dirs[1].appendingPathComponent("draft.ocr.jsonl"), encoding: .utf8)
for (index, record) in records.split(separator: "\n").enumerated() {
    let row = try JSONSerialization.jsonObject(with: Data(record.utf8)) as! [String: Any]
    let expected = "crops/p01-l0\(index + 1).png"
    precondition(row["crop"] as? String == expected)
    let cut = load(dirs[1].appendingPathComponent(expected))
    let x = floor(((row["x"] as! Double) - 0.01) * 1000)
    let y = floor(((row["y"] as! Double) - 0.01) * 800)
    let rect = CGRect(x: Int(x), y: Int(y), width: cut.width, height: cut.height)
    let original = scan.cropping(to: rect)!
    precondition(cut.width > 280 && cut.height < 100)
    precondition(pixels(cut).contains(0) && pixels(cut) == pixels(original))
}
