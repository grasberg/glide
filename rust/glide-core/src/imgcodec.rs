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

/// Fast base64 decode that tolerates optional ASCII whitespace (matching Chromium data URLs).
fn decode_b64(b64: &str) -> Option<Vec<u8>> {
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
    let (fmt, b64) = parse_data_url(url)?;
    let raw = decode_b64(b64)?;
    if raw.is_empty() {
        return None;
    }
    match fmt {
        ImageFormat::Jpeg => {
            let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
            let mut dec = JpegDecoder::new_with_options(Cursor::new(&raw), options);
            let rgb = dec.decode().ok()?;
            let info = dec.info()?;
            let w = info.width as usize;
            let h = info.height as usize;
            if w == 0 || h == 0 || rgb.len() != w * h * 3 {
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
            let mut buf = vec![0u8; reader.output_buffer_size()];
            let info = reader.next_frame(&mut buf).ok()?;
            let w = info.width as usize;
            let h = info.height as usize;
            if w == 0 || h == 0 {
                return None;
            }
            let src = &buf[..info.buffer_size()];
            let rgb = match info.color_type {
                png::ColorType::Rgb => src.to_vec(),
                png::ColorType::Rgba => {
                    let mut out = Vec::with_capacity(w * h * 3);
                    for px in src.as_chunks::<4>().0 {
                        out.extend_from_slice(&px[..3]);
                    }
                    out
                }
                png::ColorType::Grayscale => {
                    let mut out = Vec::with_capacity(w * h * 3);
                    for &g in src {
                        out.push(g);
                        out.push(g);
                        out.push(g);
                    }
                    out
                }
                png::ColorType::GrayscaleAlpha => {
                    let mut out = Vec::with_capacity(w * h * 3);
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
            if rgb.len() != w * h * 3 {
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
            let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
            let mut dec = JpegDecoder::new_with_options(Cursor::new(&raw), options);
            dec.decode_headers().ok()?;
            let info = dec.info()?;
            let w = info.width as usize;
            let h = info.height as usize;
            if w == 0 || h == 0 || w.saturating_mul(h) > max_pixels {
                return None;
            }
            let bgra = dec.decode().ok()?;
            if bgra.len() != w * h * 4 {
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
            if w == 0 || h == 0 || w.saturating_mul(h) > max_pixels {
                return None;
            }
            let mut buf = vec![0u8; reader.output_buffer_size()];
            let info = reader.next_frame(&mut buf).ok()?;
            let src = &buf[..info.buffer_size()];
            let mut bgra = Vec::with_capacity(w * h * 4);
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
    let wf = width as f64;
    let hf = height as f64;

    if let Some((ax, ay, aw, ah)) = area {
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

/// Vertical scroll verification directly on 3-byte RGB buffers (same math as pixels::scroll_moved).
pub fn scroll_moved_rgb(
    a: &[u8],
    b: &[u8],
    width: usize,
    height: usize,
    x: f64,
    y: f64,
    dy: f64,
) -> bool {
    if !(x >= 0.0 && y >= 0.0 && x <= 1000.0 && y <= 1000.0) || dy == 0.0 || !dy.is_finite() {
        return false;
    }
    let expected = match width.checked_mul(height).and_then(|v| v.checked_mul(3)) {
        Some(v) => v,
        None => return false,
    };
    if width < 32 || height < 32 || a.len() != expected || b.len() != expected {
        return false;
    }

    let cx = ((x * (width as f64 - 1.0)) / 1000.0).round() as isize;
    let cy = ((y * (height as f64 - 1.0)) / 1000.0).round() as isize;
    let gap = (width / 55).max(2) as isize;
    let stride = width * 3;

    #[derive(Clone, Copy)]
    struct Sample {
        idx: usize,
        row: isize,
        b0: u8,
        b1: u8,
        b2: u8,
        line_bit: u16,
    }

    let radius = ((height as f64) * 0.38).ceil() as isize;
    let row_start = (cy - radius).max(0) as usize;
    let row_end = (cy + radius).min(height as isize).max(0) as usize;
    let row_step = (((height as f64) / 100.0).ceil() as usize).max(1);

    let mut samples = Vec::with_capacity(256);
    let mut row = row_start;
    while row < row_end {
        let row_off = row * stride;
        for line in -4isize..=4isize {
            let col = cx + line * gap;
            if col < 0 || col >= width as isize {
                continue;
            }
            let idx = row_off + (col as usize) * 3;
            let b0 = b[idx];
            let b1 = b[idx + 1];
            let b2 = b[idx + 2];
            let dist = a[idx].abs_diff(b0) as u16
                + a[idx + 1].abs_diff(b1) as u16
                + a[idx + 2].abs_diff(b2) as u16;
            if dist > 105 {
                samples.push(Sample {
                    idx,
                    row: row as isize,
                    b0,
                    b1,
                    b2,
                    line_bit: 1u16 << ((line + 4) as u32),
                });
            }
        }
        row += row_step;
    }

    if samples.len() < 12 {
        return false;
    }

    let max_shift_f = (height as f64) * 0.88;
    let min_span = (height as f64) * 0.08;
    let h_isize = height as isize;
    let stride_isize = stride as isize;

    let best = |direction: isize| -> usize {
        let mut score = 0usize;
        let mut shift = 2isize;
        while (shift as f64) < max_shift_f {
            let delta = shift * direction;
            let byte_delta = delta * stride_isize;
            let mut total = 0usize;
            let mut hits = 0usize;
            let mut lines: u16 = 0;
            let mut first = h_isize;
            let mut last = 0isize;

            for s in &samples {
                let from = s.row + delta;
                if from < 0 || from >= h_isize {
                    continue;
                }
                total += 1;
                let ai = (s.idx as isize + byte_delta) as usize;
                let (a0, a1, a2) = unsafe {
                    (
                        *a.get_unchecked(ai),
                        *a.get_unchecked(ai + 1),
                        *a.get_unchecked(ai + 2),
                    )
                };
                let dist = a0.abs_diff(s.b0) as u16
                    + a1.abs_diff(s.b1) as u16
                    + a2.abs_diff(s.b2) as u16;
                if dist < 56 {
                    hits += 1;
                    lines |= s.line_bit;
                    if s.row < first {
                        first = s.row;
                    }
                    if s.row > last {
                        last = s.row;
                    }
                }
            }
            if hits >= 12
                && (lines & lines.wrapping_sub(1)) != 0
                && ((last - first) as f64) >= min_span
                && (hits as f64) >= (total as f64) * 0.65
                && hits > score {
                    score = hits;
                }
            shift += 1;
        }
        score
    };

    let dir = if dy > 0.0 { 1isize } else { -1isize };
    let forward = best(dir);
    (forward as f64) >= (samples.len() as f64) * 0.25
        && (forward as f64) > (best(-dir) as f64) * 1.12
}

/// Compare a region between two JPEG/PNG data URLs.
pub fn patch_matches_data_url(
    old_url: &str,
    cur_url: &str,
    is_click: bool,
    step_x: f64,
    step_y: f64,
    area: Option<(f64, f64, f64, f64)>,
) -> Option<bool> {
    if old_url == cur_url {
        return decode_data_url_rgb(old_url).map(|_| true);
    }
    let a = decode_data_url_rgb(old_url)?;
    let b = decode_data_url_rgb(cur_url)?;
    Some(patch_matches_rgb_region(&a, &b, is_click, step_x, step_y, area))
}

/// Verify vertical scroll movement between two JPEG/PNG data URLs.
pub fn scroll_check_data_url(
    before_url: &str,
    after_url: &str,
    x: f64,
    y: f64,
    dy: f64,
) -> Option<bool> {
    let a = decode_data_url_rgb(before_url)?;
    let b = decode_data_url_rgb(after_url)?;
    if a.width != b.width || a.height != b.height {
        return Some(false);
    }
    Some(scroll_moved_rgb(&a.rgb, &b.rgb, a.width, a.height, x, y, dy))
}
