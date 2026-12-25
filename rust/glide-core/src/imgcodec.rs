// Part 8: Direct Rust SIMD JPEG (zune-jpeg) & PNG data-URL decoding, in-place
// region comparison (patchMatchesDataUrl), scroll verification (scrollCheckDataUrl),
// and BGRA frame decoding for OCR (decodeDataUrlBgra).
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::io::Cursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

enum ImageFormat {
    Jpeg,
    Png,
}

#[derive(Clone)]
pub struct DecodedRgb {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>, // 3 bytes per pixel (R, G, B)
}

fn parse_data_url(url: &str) -> Option<(ImageFormat, &str)> {
    if let Some(rest) = url.strip_prefix("data:image/jpeg;base64,") {
        Some((ImageFormat::Jpeg, rest))
    } else if let Some(rest) = url.strip_prefix("data:image/jpg;base64,") {
        Some((ImageFormat::Jpeg, rest))
    } else if let Some(rest) = url.strip_prefix("data:image/png;base64,") {
        Some((ImageFormat::Png, rest))
    } else {
        None
    }
}

/// Maximum base64 bytes accepted by data-URL helpers (~48 MiB decoded).
const MAX_DATA_URL_B64: usize = 64 * 1024 * 1024;
/// Default pixel cap for `decode_data_url_rgb` (e.g. 8K UHD = ~33.2M px).
const DEFAULT_MAX_PIXELS: usize = 40_000_000;

/// Fast base64 decode that tolerates optional ASCII whitespace (matching Chromium data URLs).
fn decode_b64(b64: &str) -> Option<Vec<u8>> {
    if b64.len() > MAX_DATA_URL_B64 {
        return None;
    }
    if !b64.bytes().any(|b| b.is_ascii_whitespace()) {
        return STANDARD.decode(b64).ok();
    }
    let cleaned: Vec<u8> = b64
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    STANDARD.decode(&cleaned).ok()
}

/// Width and height of a JPEG or PNG data URL, from its first bytes.
pub fn data_url_size(url: &str) -> Option<(usize, usize)> {
    let (fmt, b64) = parse_data_url(url)?;
    let raw = decode_b64(b64)?;
    match fmt {
        ImageFormat::Jpeg => {
            let mut dec = JpegDecoder::new(Cursor::new(&raw));
            dec.decode_headers().ok()?;
            let info = dec.info()?;
            Some((info.width as usize, info.height as usize))
        }
        ImageFormat::Png => {
            let reader = png::Decoder::new(Cursor::new(&raw)).read_info().ok()?;
            Some((reader.info().width as usize, reader.info().height as usize))
        }
    }
}

pub fn decode_data_url_rgb(url: &str) -> Option<DecodedRgb> {
    decode_data_url_rgb_bounded(url, DEFAULT_MAX_PIXELS)
}

pub fn decode_data_url_rgb_bounded(url: &str, max_pixels: usize) -> Option<DecodedRgb> {
    let (fmt, b64) = parse_data_url(url)?;
    let raw = decode_b64(b64)?;
    if raw.is_empty() {
        return None;
    }
    match fmt {
        ImageFormat::Jpeg => {
            let options = DecoderOptions::default()
                .jpeg_set_out_colorspace(ColorSpace::RGB)
                .set_max_width(16_384)
                .set_max_height(16_384);
            let mut dec = JpegDecoder::new_with_options(Cursor::new(&raw), options);
            dec.decode_headers().ok()?;
            let hdr = dec.info()?;
            let w = hdr.width as usize;
            let h = hdr.height as usize;
            let pixels = w.checked_mul(h)?;
            let byte_len = pixels.checked_mul(3)?;
            if w == 0 || h == 0 || pixels > max_pixels {
                return None;
            }
            let rgb = dec.decode().ok()?;
            let info = dec.info()?;
            if info.width as usize != w || info.height as usize != h || rgb.len() != byte_len {
                return None;
            }
            Some(DecodedRgb {
                width: w,
                height: h,
                rgb,
            })
        }
        ImageFormat::Png => {
            let mut dec = png::Decoder::new(Cursor::new(&raw));
            dec.set_transformations(
                png::Transformations::EXPAND | png::Transformations::STRIP_16,
            );
            let mut reader = dec.read_info().ok()?;
            let hdr = reader.info();
            let w = hdr.width as usize;
            let h = hdr.height as usize;
            let pixels = w.checked_mul(h)?;
            let out_rgb_bytes = pixels.checked_mul(3)?;
            let max_raw_bytes = pixels.checked_mul(4)?;
            if w == 0
                || h == 0
                || pixels > max_pixels
                || reader.output_buffer_size() > max_raw_bytes
            {
                return None;
            }
            let mut buf = vec![0u8; reader.output_buffer_size()];
            let info = reader.next_frame(&mut buf).ok()?;
            if info.width as usize != w || info.height as usize != h {
                return None;
            }
            let src = &buf[..info.buffer_size()];
            let rgb = match info.color_type {
                png::ColorType::Rgb => src.to_vec(),
                png::ColorType::Rgba => {
                    let mut out = Vec::with_capacity(out_rgb_bytes);
                    for px in src.as_chunks::<4>().0 {
                        out.extend_from_slice(&px[..3]);
                    }
                    out
                }
                png::ColorType::Grayscale => {
                    let mut out = Vec::with_capacity(out_rgb_bytes);
                    for &g in src {
                        out.push(g);
                        out.push(g);
                        out.push(g);
                    }
                    out
                }
                png::ColorType::GrayscaleAlpha => {
                    let mut out = Vec::with_capacity(out_rgb_bytes);
                    for px in src.as_chunks::<2>().0 {
                        let g = px[0];
                        out.push(g);
                        out.push(g);
                        out.push(g);
                    }
                    out
                }
                _ => return None,
            };
            if rgb.len() != out_rgb_bytes {
                return None;
            }
            Some(DecodedRgb {
                width: w,
                height: h,
                rgb,
            })
        }
    }
}

/// Decode a JPEG/PNG data URL into Electron-compatible BGRA (4 bytes/pixel).
pub fn decode_data_url_bgra(url: &str, max_pixels: usize) -> Option<(usize, usize, Vec<u8>)> {
    let (fmt, b64) = parse_data_url(url)?;
    let raw = decode_b64(b64)?;
    if raw.is_empty() {
        return None;
    }
    match fmt {
        ImageFormat::Jpeg => {
            let options = DecoderOptions::default()
                .jpeg_set_out_colorspace(ColorSpace::BGRA)
                .set_max_width(16_384)
                .set_max_height(16_384);
            let mut dec = JpegDecoder::new_with_options(Cursor::new(&raw), options);
            dec.decode_headers().ok()?;
            let info = dec.info()?;
            let w = info.width as usize;
            let h = info.height as usize;
            let pixels = w.checked_mul(h)?;
            let byte_len = pixels.checked_mul(4)?;
            if w == 0 || h == 0 || pixels > max_pixels {
                return None;
            }
            let bgra = dec.decode().ok()?;
            let out_info = dec.info()?;
            if out_info.width as usize != w || out_info.height as usize != h || bgra.len() != byte_len {
                return None;
            }
            Some((w, h, bgra))
        }
        ImageFormat::Png => {
            let mut dec = png::Decoder::new(Cursor::new(&raw));
            dec.set_transformations(
                png::Transformations::EXPAND | png::Transformations::STRIP_16,
            );
            let mut reader = dec.read_info().ok()?;
            let hdr = reader.info();
            let w = hdr.width as usize;
            let h = hdr.height as usize;
            let pixels = w.checked_mul(h)?;
            let byte_len = pixels.checked_mul(4)?;
            if w == 0
                || h == 0
                || pixels > max_pixels
                || reader.output_buffer_size() > byte_len
            {
                return None;
            }
            let mut buf = vec![0u8; reader.output_buffer_size()];
            let info = reader.next_frame(&mut buf).ok()?;
            if info.width as usize != w || info.height as usize != h {
                return None;
            }
            let src = &buf[..info.buffer_size()];
            let mut bgra = Vec::with_capacity(byte_len);
            match info.color_type {
                png::ColorType::Rgba => {
                    for px in src.as_chunks::<4>().0 {
                        bgra.push(px[2]);
                        bgra.push(px[1]);
                        bgra.push(px[0]);
                        bgra.push(px[3]);
                    }
                }
                png::ColorType::Rgb => {
                    for px in src.as_chunks::<3>().0 {
                        bgra.push(px[2]);
                        bgra.push(px[1]);
                        bgra.push(px[0]);
                        bgra.push(255);
                    }
                }
                png::ColorType::Grayscale => {
                    for &g in src {
                        bgra.push(g);
                        bgra.push(g);
                        bgra.push(g);
                        bgra.push(255);
                    }
                }
                png::ColorType::GrayscaleAlpha => {
                    for px in src.as_chunks::<2>().0 {
                        let g = px[0];
                        bgra.push(g);
                        bgra.push(g);
                        bgra.push(g);
                        bgra.push(px[1]);
                    }
                }
                _ => return None,
            }
            if bgra.len() != byte_len {
                return None;
            }
            Some((w, h, bgra))
        }
    }
}

#[inline]
fn crop_rect(
    width: usize,
    height: usize,
    is_click: bool,
    step_x: f64,
    step_y: f64,
    area: Option<(f64, f64, f64, f64)>,
) -> Option<(usize, usize, usize, usize)> {
    const EDGE: isize = 4;
    const CLICK_W: usize = 240;
    const CLICK_H: usize = 108;
    if width == 0 || height == 0 {
        return None;
    }
    let wf = width as f64;
    let hf = height as f64;

    if let Some((ax, ay, aw, ah)) = area {
        if !(ax.is_finite() && ay.is_finite() && aw.is_finite() && ah.is_finite() && aw > 0.0 && ah > 0.0) {
            return None;
        }
        let left = (((ax * wf) / 1000.0).floor() as isize - EDGE).max(0) as usize;
        let top = (((ay * hf) / 1000.0).floor() as isize - EDGE).max(0) as usize;
        let right = ((((ax + aw) * wf) / 1000.0).ceil() as isize + EDGE).min(width as isize);
        let bottom = ((((ay + ah) * hf) / 1000.0).ceil() as isize + EDGE).min(height as isize);
        if right <= left as isize || bottom <= top as isize {
            return None;
        }
        return Some((left, top, right as usize - left, bottom as usize - top));
    }

    if !is_click {
        return Some((0, 0, width, height));
    }
    if !(step_x.is_finite() && step_y.is_finite()) {
        return None;
    }

    let w = CLICK_W.min(width);
    let h = CLICK_H.min(height);
    let x = ((step_x * wf) / 1000.0 - (w as f64) / 2.0)
        .round()
        .max(0.0)
        .min((width - w) as f64) as usize;
    let y = ((step_y * hf) / 1000.0 - (h as f64) / 2.0)
        .round()
        .max(0.0)
        .min((height - h) as f64) as usize;
    Some((x, y, w, h))
}

/// Compare two decoded RGB frames directly in-place on their crop subrectangles
/// without allocating cropped intermediate buffers.
pub fn patch_matches_rgb_region(
    a: &DecodedRgb,
    b: &DecodedRgb,
    is_click: bool,
    step_x: f64,
    step_y: f64,
    area: Option<(f64, f64, f64, f64)>,
) -> bool {
    let Some((ax, ay, aw, ah)) = crop_rect(a.width, a.height, is_click, step_x, step_y, area)
    else {
        return false;
    };
    let Some((bx, by, bw, bh)) = crop_rect(b.width, b.height, is_click, step_x, step_y, area)
    else {
        return false;
    };
    if aw != bw || ah != bh || aw == 0 || ah == 0 {
        return false;
    }

    let pixels = aw * ah;
    let min_lim = if area.is_some() { 78usize } else { 0usize };
    let pct_lim = ((pixels as f64) * 0.003).ceil() as usize;
    let limit = 320usize.min(min_lim.max(pct_lim));

    let a_stride = a.width * 3;
    let b_stride = b.width * 3;
    let row_bytes = aw * 3;
    let mut different = 0usize;

    for row in 0..ah {
        let a_off = (ay + row) * a_stride + ax * 3;
        let b_off = (by + row) * b_stride + bx * 3;
        let ar = &a.rgb[a_off..a_off + row_bytes];
        let br = &b.rgb[b_off..b_off + row_bytes];
        if ar == br {
            continue;
        }
        let mut i = 0usize;
        while i < row_bytes {
            let d = ar[i].abs_diff(br[i]) as u16
                + ar[i + 1].abs_diff(br[i + 1]) as u16
                + ar[i + 2].abs_diff(br[i + 2]) as u16;
            if d > 84 {
                different += 1;
                if different > limit {
                    return false;
                }
            }
            i += 3;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }

    fn fake_png_url(width: u32, height: u32) -> String {
        let mut raw = Vec::with_capacity(33);
        raw.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        raw.extend_from_slice(&13u32.to_be_bytes());
        let mut ihdr = Vec::with_capacity(17);
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        raw.extend_from_slice(&ihdr);
        raw.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        format!("data:image/png;base64,{}", STANDARD.encode(&raw))
    }

    #[test]
    fn rejects_oversized_png_dimensions_and_b64() {
        let bomb = fake_png_url(65_536, 65_536);
        assert!(decode_data_url_rgb(&bomb).is_none());
        assert!(decode_data_url_bgra(&bomb, DEFAULT_MAX_PIXELS).is_none());
        let huge = "A".repeat(MAX_DATA_URL_B64 + 1);
        assert!(decode_b64(&huge).is_none());
    }
}
