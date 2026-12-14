import Foundation
import ImageIO
import PDFKit
import Vision

private struct Request: Decodable {
    let input, output: String
    let languages: [String]
    let ranges: [[Int]]
    let band: [Double]?
    let flag: Double
}

private enum Failure: Int32, Error {
    case input = 1, selection, language, recognition, output
}

private struct Line: Encodable {
    let page: Int
    let source, text: String
    let conf: Double
    let alts: [String]
    let x, y, w, h: Double
    var crop: String?

    // Vision and PDFKit both start at the bottom left. The file format and
    // CGImage.cropping use the top left of the displayed page.
    init(_ page: Int, _ text: String, _ rect: CGRect, _ size: CGSize,
         candidates: [VNRecognizedText] = []) {
        self.page = page
        self.text = text
        source = candidates.isEmpty ? "text-layer" : "vision"
        conf = (Double(candidates.first?.confidence ?? 1) * 100).rounded() / 100
        alts = candidates.dropFirst().map { $0.string }
        x = rect.minX / size.width
        y = 1 - rect.maxY / size.height
        w = rect.width / size.width
        h = rect.height / size.height
    }

    var center: Double { y + h / 2 }
    var padded: CGRect {
        CGRect(x: x, y: y, width: w, height: h).insetBy(dx: -0.01, dy: -0.01)
    }
}

private func rows(_ lines: [Line]) -> [[Line]] {
    var result = [[Line]]()
    var bottom = -1.0
    for line in lines.sorted(by: { $0.center < $1.center }) {
        if line.center > bottom {
            result.append([])
        }
        bottom = max(bottom, line.y + line.h)
        result[result.count - 1].append(line)
    }
    return result.map { $0.sorted { $0.x < $1.x } }
}

private func layer(_ page: PDFPage, _ number: Int) throws -> [Line] {
    guard let text = page.string, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    else { return [] }
    let transform = page.transform(for: .cropBox)
    let box = page.bounds(for: .cropBox).applying(transform)
    let range = NSRange(location: 0, length: page.numberOfCharacters)
    guard let selection = page.selection(for: range), !box.isEmpty else { throw Failure.input }
    var lines = [Line]()
    for part in selection.selectionsByLine() {
        guard let label = part.string?.trimmingCharacters(in: .newlines), !label.isEmpty else { continue }
        let bounds = part.bounds(for: page).applying(transform).intersection(box)
        guard !bounds.isEmpty else { continue }
        let rect = bounds.offsetBy(dx: -box.minX, dy: -box.minY)
        lines.append(Line(number, label, rect, box.size))
    }
    // An empty result lets the caller recognize the page when no line has usable bounds.
    return lines
}

private func render(_ page: PDFPage) throws -> CGImage {
    let size = page.bounds(for: .cropBox).applying(page.transform(for: .cropBox)).size
    guard size.width > 0, size.height > 0, size.width.isFinite, size.height.isFinite
    else { throw Failure.input }
    let scale = min(300 / 72.0, 4096 / max(size.width, size.height))
    guard let ctx = CGContext(data: nil, width: Int(ceil(size.width * scale)),
                              height: Int(ceil(size.height * scale)), bitsPerComponent: 8,
                              bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
    else { throw Failure.input }
    ctx.scaleBy(x: scale, y: scale)
    ctx.setFillColor(gray: 1, alpha: 1)
    ctx.fill(CGRect(origin: .zero, size: size))
    page.draw(with: .cropBox, to: ctx)
    guard let image = ctx.makeImage() else { throw Failure.input }
    return image
}

private func raster(_ url: URL) throws -> CGImage {
    guard let src = CGImageSourceCreateWithURL(url as CFURL, nil),
          let type = CGImageSourceGetType(src) as String?, ["public.png", "public.jpeg"].contains(type)
    else { throw Failure.input }
    let options: [CFString: Any] = [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: 4096
    ]
    guard let image = CGImageSourceCreateThumbnailAtIndex(src, 0, options as CFDictionary)
    else { throw Failure.input }
    return image
}

private func crop(_ image: CGImage, _ rect: CGRect, _ url: URL) throws {
    let pixels = rect.applying(CGAffineTransform(scaleX: CGFloat(image.width), y: CGFloat(image.height)))
    guard let cut = image.cropping(to: pixels.integral),
          let dst = CGImageDestinationCreateWithURL(url as CFURL, "public.png" as CFString, 1, nil)
    else { throw Failure.output }
    CGImageDestinationAddImage(dst, cut, nil)
    guard CGImageDestinationFinalize(dst) else { throw Failure.output }
}

private final class Extraction {
    let request: Request
    let output: URL
    var pages = 0, lines = 0, crops = 0, calls = 0

    init(_ request: Request) {
        self.request = request
        output = URL(fileURLWithPath: request.output, isDirectory: true)
    }

    func recognize(_ image: CGImage, _ number: Int) throws -> [Line] {
        let task = VNRecognizeTextRequest()
        task.recognitionLevel = .accurate
        guard let supported = try? task.supportedRecognitionLanguages() else { throw Failure.recognition }
        guard request.languages.allSatisfy(supported.contains) else { throw Failure.language }
        task.recognitionLanguages = request.languages
        task.usesLanguageCorrection = true
        calls += 1
        do {
            try VNImageRequestHandler(cgImage: image, options: [:]).perform([task])
        } catch { throw Failure.recognition }
        let unit = CGRect(x: 0, y: 0, width: 1, height: 1)
        return (task.results ?? []).compactMap { observation in
            let candidates = observation.topCandidates(3)
            let rect = observation.boundingBox.intersection(unit)
            guard let top = candidates.first, !rect.isEmpty else { return nil }
            return Line(number, top.string, rect, unit.size, candidates: candidates)
        }
    }

    func run() throws {
        let url = URL(fileURLWithPath: request.input)
        var doc: PDFDocument?
        if url.pathExtension.lowercased() == "pdf" {
            guard let pdf = PDFDocument(url: url), !pdf.isLocked, pdf.pageCount > 0
            else { throw Failure.input }
            doc = pdf
        }
        let count = doc?.pageCount ?? 1
        guard request.ranges.allSatisfy({ $0[1] <= count }) else { throw Failure.selection }
        try FileManager.default.createDirectory(at: output.appendingPathComponent("crops"),
                                                withIntermediateDirectories: false)
        var json = Data()
        var draft = "# OCR draft\n"
        for number in 1...count {
            if !request.ranges.isEmpty && !request.ranges.contains(where: { ($0[0]...$0[1]).contains(number) }) {
                continue
            }
            try autoreleasepool {
                let page = doc?.page(at: number - 1)
                if doc != nil && page == nil { throw Failure.input }
                pages += 1
                if let band = request.band {
                    let rect = CGRect(x: 0, y: band[0], width: 1, height: band[1] - band[0])
                    let name = String(format: "crops/clip-p%02d.png", number)
                    try crop(page.map(render) ?? raster(url), rect, output.appendingPathComponent(name))
                    crops += 1
                    return
                }
                var records = try page.map { try layer($0, number) } ?? []
                var scan: CGImage?
                if records.isEmpty {
                    let image = try page.map(render) ?? raster(url)
                    records = try recognize(image, number)
                    scan = image
                }
                draft += "\n## Page \(number)\n\n"
                var index = 0
                for row in rows(records) {
                    var cells = [String]()
                    for var line in row {
                        index += 1
                        if let image = scan, line.conf <= request.flag {
                            let name = String(format: "crops/p%02d-l%02d.png", number, index)
                            try crop(image, line.padded, output.appendingPathComponent(name))
                            line.crop = name
                            crops += 1
                        }
                        try json.append(JSONEncoder().encode(line))
                        json.append(10)
                        cells.append(line.text)
                        lines += 1
                    }
                    draft += cells.joined(separator: " | ") + "\n"
                }
            }
        }
        if request.band == nil {
            try json.write(to: output.appendingPathComponent("draft.ocr.jsonl"))
            try Data(draft.utf8).write(to: output.appendingPathComponent("draft.ocr.md"))
        }
    }
}

// Rust owns both buffers for this call. Never forward framework diagnostics or text.
@_cdecl("achan_extract")
public func extract(_ bytes: UnsafePointer<UInt8>, _ count: Int,
                    _ counts: UnsafeMutablePointer<UInt64>) -> Int32 {
    autoreleasepool {
        do {
            let request = try JSONDecoder().decode(Request.self, from: Data(bytes: bytes, count: count))
            let job = Extraction(request)
            try job.run()
            counts[0] = UInt64(job.pages)
            counts[1] = UInt64(job.lines)
            counts[2] = UInt64(job.crops)
            counts[3] = UInt64(job.calls)
            return 0
        } catch let failure as Failure {
            return failure.rawValue
        } catch { return Failure.output.rawValue }
    }
}
