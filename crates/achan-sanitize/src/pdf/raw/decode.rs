//! Decoding is limited to structural streams. Never decompress page content.
use super::{Dictionary, Error, Object, Result, integer};
use flate2::{Decompress, FlushDecompress, Status};

fn inflate(bytes: &[u8], limit: usize, budget: &mut u64) -> Result<Vec<u8>> {
    let mut decoder = Decompress::new(true);
    let mut output = Vec::new();
    let mut block = [0; 8192];
    loop {
        let start = decoder.total_in() as usize;
        let before = decoder.total_out();
        // Charge even malformed payloads. The enclosing ZIP may continue
        // inspecting more PDFs after a refusal.
        let window = block.len().min((*budget as usize) + 1);
        let status =
            decoder.decompress(&bytes[start..], &mut block[..window], FlushDecompress::None);
        let n = (decoder.total_out() - before) as usize;
        let remaining = *budget;
        *budget = budget.saturating_sub(n as u64);
        if n as u64 > remaining || n > limit - output.len() {
            return Err(Error::Limit);
        }
        let status = status.map_err(|_| Error::Invalid)?;
        output.extend_from_slice(&block[..n]);
        let end = decoder.total_in() as usize;
        if status == Status::StreamEnd {
            return (end == bytes.len()).then_some(output).ok_or(Error::Invalid);
        }
        if start == end && n == 0 {
            return Err(Error::Invalid);
        }
    }
}

fn paeth(left: u8, up: u8, corner: u8) -> u8 {
    let p = left as i16 + up as i16 - corner as i16;
    [left, up, corner]
        .into_iter()
        .min_by_key(|&v| (p - v as i16).abs())
        .unwrap()
}

// Reconstruct the byte rows in place, discarding one filter byte per row.
fn png(data: &mut Vec<u8>, width: usize) -> Result<()> {
    if width == 0 || !data.len().is_multiple_of(width + 1) {
        return Err(Error::Invalid);
    }
    let mut dst = 0;
    for row in (0..data.len()).step_by(width + 1) {
        let filter = data[row];
        for i in 0..width {
            let left = if i > 0 { data[dst - 1] } else { 0 };
            let up = if row > 0 { data[dst - width] } else { 0 };
            let corner = if row > 0 && i > 0 {
                data[dst - width - 1]
            } else {
                0
            };
            let prediction = match filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((left as u16 + up as u16) / 2) as u8,
                4 => paeth(left, up, corner),
                _ => return Err(Error::Invalid),
            };
            data[dst] = data[row + 1 + i].wrapping_add(prediction);
            dst += 1;
        }
    }
    data.truncate(dst);
    Ok(())
}

fn single(value: Object) -> Result<Object> {
    match value {
        Object::Array(mut items) if items.len() == 1 => Ok(items.remove(0)),
        Object::Array(_) => Err(Error::Invalid),
        value => Ok(value),
    }
}

pub(super) fn decode(
    dict: &mut Dictionary,
    mut data: Vec<u8>,
    // (row count, record size) for xref streams only
    rows: Option<(usize, usize)>,
    budget: &mut u64,
) -> Result<Vec<u8>> {
    let filter = dict.remove(b"Filter").map(single).transpose()?;
    let params = dict.remove(b"DecodeParms").map(single).transpose()?;
    let mut predictor = 1;
    if let Some(params) = params
        && !matches!(params, Object::Null)
    {
        let p = params.as_dict().map_err(|_| Error::Invalid)?;
        if filter.is_none()
            || p.iter().any(|(k, _)| {
                !matches!(
                    k.as_slice(),
                    b"Predictor" | b"Columns" | b"Colors" | b"BitsPerComponent"
                )
            })
        {
            return Err(Error::Invalid);
        }
        let param = |k: &[u8], default| if p.has(k) { integer(p, k) } else { Ok(default) };
        predictor = param(b"Predictor", 1)?;
        let columns = param(b"Columns", 1)?;
        if columns == 0
            || param(b"Colors", 1)? != 1
            || param(b"BitsPerComponent", 8)? != 8
            || (predictor != 1
                && (!(10..=15).contains(&predictor)
                    || Some(columns) != rows.map(|(_, width)| width)))
        {
            return Err(Error::Invalid);
        }
    }
    let max = rows.map(|(count, width)| count * (width + usize::from(predictor != 1)));
    if let Some(filter) = filter {
        if filter.as_name().ok() != Some(b"FlateDecode") {
            return Err(Error::Invalid);
        }
        data = inflate(&data, max.unwrap_or(*budget as usize), budget)?;
    } else {
        *budget = budget.checked_sub(data.len() as u64).ok_or(Error::Limit)?;
    }
    if max.is_some_and(|size| size != data.len()) {
        return Err(Error::Invalid);
    }
    if let Some((_, width)) = rows
        && predictor != 1
    {
        png(&mut data, width)?;
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    #[test]
    fn png_rows_use_the_previous_decoded_bytes() {
        let mut data = vec![0, 250, 1, 1, 255, 3, 2, 2, 1, 3, 5, 4, 4, 1, 1];
        png(&mut data, 2).unwrap();
        assert_eq!(data, [250, 1, 255, 2, 1, 3, 5, 8, 6, 9]);
        assert!(png(&mut vec![5, 0], 1).is_err());
        assert!(png(&mut vec![1, 2], 2).is_err());
    }

    #[test]
    fn one_complete_zlib_member_within_budget() {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&[42; 16384]).unwrap();
        let mut bytes = encoder.finish().unwrap();
        let mut budget = 16384;
        assert_eq!(inflate(&bytes, 16384, &mut budget).unwrap(), [42; 16384]);
        assert_eq!(budget, 0);
        let mut short = 16383;
        assert_eq!(inflate(&bytes, 16384, &mut short), Err(Error::Limit));
        assert_eq!(short, 0);
        assert!(inflate(&bytes[..bytes.len() - 1], 16384, &mut 16384).is_err());
        bytes.push(0);
        assert!(inflate(&bytes, 16384, &mut 16384).is_err());
    }
}
