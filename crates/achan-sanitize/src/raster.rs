use super::{Error, Report, Result};
use image::{ImageFormat, ImageReader};
use std::{io::Cursor, ops::Range};

struct Segment {
    span: Range<usize>,
    field: &'static str,
}

fn png(data: &[u8]) -> Result<Vec<Segment>> {
    let mut segments = vec![];
    let mut start = 8;
    loop {
        let header = data.get(start..start + 8).ok_or(Error::Invalid)?;
        let size = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let end = start
            .checked_add(12)
            .and_then(|n| n.checked_add(size))
            .filter(|&n| n <= data.len())
            .ok_or(Error::Invalid)?;
        let field = match &header[4..] {
            b"IEND" if size == 0 && end == data.len() => return Ok(segments),
            b"IEND" => return Err(Error::Invalid),
            b"eXIf" => "exif",
            b"iTXt" | b"tEXt" | b"zTXt" if data[start + 8..end - 4].starts_with(b"Comment\0") => {
                "comment"
            }
            b"iTXt" | b"tEXt" | b"zTXt" => "text",
            b"tIME" => "modified",
            b"caBX" => "signature",
            b"IHDR" | b"PLTE" | b"IDAT" | b"tRNS" | b"sRGB" | b"gAMA" | b"cHRM" | b"iCCP"
            | b"sBIT" | b"acTL" | b"fcTL" | b"fdAT" => {
                start = end;
                continue;
            }
            _ => "other_chunk",
        };
        segments.push(Segment {
            span: start..end,
            field,
        });
        start = end;
    }
}

// Walk every scan, including inter-scan markers in progressive JPEG. Never decode
// and recompress pixel data when removing a metadata segment.
fn jpeg(data: &[u8]) -> Result<Vec<Segment>> {
    let mut segments = vec![];
    let mut pos = 2;
    let mut scan = false;
    loop {
        if scan {
            pos += data[pos..]
                .iter()
                .position(|&b| b == 255)
                .ok_or(Error::Invalid)?;
        }
        let start = pos;
        if data.get(pos) != Some(&255) {
            return Err(Error::Invalid);
        }
        while data.get(pos) == Some(&255) {
            pos += 1
        }
        let marker = *data.get(pos).ok_or(Error::Invalid)?;
        pos += 1;
        match marker {
            0 | 208..=215 if scan => continue,
            217 if pos == data.len() => return Ok(segments),
            0 | 216 | 217 => return Err(Error::Invalid),
            _ => {}
        }
        let len = u16::from_be_bytes(
            data.get(pos..pos + 2)
                .ok_or(Error::Invalid)?
                .try_into()
                .unwrap(),
        ) as usize;
        if len < 2 || pos + len > data.len() {
            return Err(Error::Invalid);
        }
        let payload = &data[pos + 2..pos + len];
        pos += len;
        scan = marker == 218;
        let field = match marker {
            224 if payload.starts_with(b"JFIF\0") && payload.len() == 14 => continue,
            225 if payload.starts_with(b"Exif") => "exif",
            225 => "xmp",
            226 if payload.starts_with(b"ICC_PROFILE\0") && payload.len() >= 14 => continue,
            235 if payload.starts_with(b"JP") => "signature",
            237 => "iptc",
            238 if payload.starts_with(b"Adobe") && payload.len() == 12 => continue,
            224..=239 => "application",
            254 => "comment",
            // Baseline, extended and progressive frames, Huffman, scan,
            // quantization and restart interval markers.
            192..=194 | 196 | 218 | 219 | 221 => continue,
            _ => "other_marker",
        };
        segments.push(Segment {
            span: start..pos,
            field,
        });
    }
}

fn segments(data: &[u8], kind: &str) -> Result<Vec<Segment>> {
    let format = if kind == "png" {
        ImageFormat::Png
    } else {
        ImageFormat::Jpeg
    };
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    reader.limits(limits);
    reader.decode().map_err(|_| Error::Invalid)?;
    if kind == "png" { png(data) } else { jpeg(data) }
}

pub(super) fn inspect(data: &[u8], report: &mut Report) -> Result<()> {
    for item in segments(data, report.format)? {
        if item.field == "signature" {
            report.refuse("signed")
        } else if item.field == "comment" {
            report.refuse("comments")
        } else {
            report.field(item.field)
        }
    }
    Ok(())
}

pub(super) fn strip(data: &[u8], kind: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    let mut pos = 0;
    for segment in segments(data, kind)? {
        out.extend_from_slice(&data[pos..segment.span.start]);
        pos = segment.span.end;
    }
    out.extend_from_slice(&data[pos..]);
    Ok(out)
}

/// Container writers preserve media bytes. A dirty or undecodable image must
/// therefore block the whole copy, even when the outer properties are empty.
pub(super) fn embedded(data: &[u8], kind: &'static str, report: &mut Report) {
    let mut image = Report::new(kind);
    if inspect(data, &mut image).is_err() {
        report.refuse("unchecked");
    } else if !image.fields.is_empty() || !image.refusals.is_empty() {
        report.refuse("embedded_metadata");
    }
}
