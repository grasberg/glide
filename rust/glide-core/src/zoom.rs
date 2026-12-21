// Part 15: Zoom coordinate boundary math, inline data-URL validation, detail
// rectangle calculation, and Rust BGRA -> resized JPEG encoding for detail views.
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use jpeg_encoder::{ColorType, Encoder};

const EPSILON: f64 = 1e-8;
const JPEG_PREFIX: &str = "data:image/jpeg;base64,";

pub fn valid_region(x: f64, y: f64, w: f64, h: f64) -> bool {
    let is_int = |v: f64| v.is_finite() && v.fract() == 0.0;
    is_int(x)
        && is_int(y)
        && is_int(w)
        && is_int(h)
        && x >= 0.0
        && y >= 0.0
        && w >= 10.0
        && h >= 10.0
        && w <= 500.0
        && h <= 500.0
        && x + w <= 1000.0
        && y + h <= 1000.0
}

/// Fast byte-level check matching `^data:image/(?:jpeg|png);base64,[a-zA-Z0-9+/]+={0,2}$`
/// with payload length divisible by 4 (replaces regex scan over multi-100 KB base64 strings!).
pub fn is_inline_image(image: &str) -> bool {
    let rest = if let Some(r) = image.strip_prefix("data:image/jpeg;base64,") {
        r
    } else if let Some(r) = image.strip_prefix("data:image/png;base64,") {
        r
    } else {
        return false;
    };
    let b = rest.as_bytes();
    if b.is_empty() || b.len() % 4 != 0 {
        return false;
    }
    let mut end = b.len();
    let mut eq = 0usize;
    while end > 0 && b[end - 1] == b'=' {
        end -= 1;
        eq += 1;
        if eq > 2 {
            return false;
        }
    }
    if end == 0 {
        return false;
    }
    b[..end]
        .iter()
        .all(|&c| matches!(c, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/'))
}

#[allow(clippy::too_many_arguments)]
pub fn matches_crop(
    bx: f64,
    by: f64,
    bw: f64,
    bh: f64,
    rx: f64,
    ry: f64,
    rw: f64,
    rh: f64,
    has_bounds: bool,
    bounds_w: f64,
    bounds_h: f64,
) -> bool {
    let check_axis = |b_start: f64, b_size: f64, r_start: f64, r_size: f64, len: Option<f64>| {
        if let Some(l) = len {
            if !l.is_finite() || l.fract() != 0.0 || l <= 0.0 || l > 9_007_199_254_740_991.0 {
                return false;
            }
        }
        if !r_start.is_finite() || !r_size.is_finite() || r_size <= 0.0 {
            return false;
        }
        let tol = match len {
            Some(l) => 1000.0 / l,
            None => 2.0,
        };
        let leading = r_start - b_start;
        let trailing = (b_start + b_size) - (r_start + r_size);
        leading >= -EPSILON
            && leading < tol + EPSILON
            && trailing >= -EPSILON
            && trailing < tol + EPSILON
    };
    let lw = if has_bounds { Some(bounds_w) } else { None };
    let lh = if has_bounds { Some(bounds_h) } else { None };
    check_axis(bx, bw, rx, rw, lw) && check_axis(by, bh, ry, rh, lh)
}

/// Bilinear resize + BGRA->RGB + JPEG encoding directly from a BGRA buffer (for detail.js).
#[allow(clippy::too_many_arguments)]
pub fn encode_bgra_jpeg(
    bgra: &[u8],
    sw: usize,
    sh: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    quality: u8,
) -> Option<String> {
    if sw == 0
        || sh == 0
        || crop_w == 0
        || crop_h == 0
        || crop_x + crop_w > sw
        || crop_y + crop_h > sh
        || bgra.len() < sw * sh * 4
    {
        return None;
    }
    let max_dim = crop_w.max(crop_h) as f64;
    let scale = (1440.0 / max_dim).min(1.0);
    let dw = ((crop_w as f64) * scale).round().max(1.0) as usize;
    let dh = ((crop_h as f64) * scale).round().max(1.0) as usize;

    let mut rgb = vec![0u8; dw * dh * 3];
    let stride = sw * 4;
    if dw == crop_w && dh == crop_h {
        for y in 0..crop_h {
            let src_row = &bgra[(crop_y + y) * stride + crop_x * 4..(crop_y + y) * stride + (crop_x + crop_w) * 4];
            let dst_row = &mut rgb[y * dw * 3..(y + 1) * dw * 3];
            for (s, d) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<3>().0.iter_mut()) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
            }
        }
    } else {
        let sx = (crop_w as f64) / (dw as f64);
        let sy = (crop_h as f64) / (dh as f64);
        let mut x0s = Vec::with_capacity(dw);
        let mut x1s = Vec::with_capacity(dw);
        let mut xws = Vec::with_capacity(dw);
        for dx in 0..dw {
            let fx = ((dx as f64) + 0.5) * sx - 0.5;
            let x0 = fx.floor().clamp(0.0, (crop_w - 1) as f64) as usize;
            let x1 = (x0 + 1).min(crop_w - 1);
            let wx = ((fx - (x0 as f64)).clamp(0.0, 1.0) * 256.0).round() as u32;
            x0s.push((crop_x + x0) * 4);
            x1s.push((crop_x + x1) * 4);
            xws.push(wx);
        }
        for dy in 0..dh {
            let fy = ((dy as f64) + 0.5) * sy - 0.5;
            let y0 = fy.floor().clamp(0.0, (crop_h - 1) as f64) as usize;
            let y1 = (y0 + 1).min(crop_h - 1);
            let wy = ((fy - (y0 as f64)).clamp(0.0, 1.0) * 256.0).round() as u32;
            let iwy = 256 - wy;
            let row0 = &bgra[(crop_y + y0) * stride..(crop_y + y0 + 1) * stride];
            let row1 = &bgra[(crop_y + y1) * stride..(crop_y + y1 + 1) * stride];
            let out_row = &mut rgb[dy * dw * 3..(dy + 1) * dw * 3];
            for dx in 0..dw {
                let x0 = x0s[dx];
                let x1 = x1s[dx];
                let wx = xws[dx];
                let iwx = 256 - wx;
                let w00 = iwx * iwy;
                let w10 = wx * iwy;
                let w01 = iwx * wy;
                let w11 = wx * wy;
                let o = dx * 3;
                let r = (row0[x0 + 2] as u32) * w00
                    + (row0[x1 + 2] as u32) * w10
                    + (row1[x0 + 2] as u32) * w01
                    + (row1[x1 + 2] as u32) * w11;
                let g = (row0[x0 + 1] as u32) * w00
                    + (row0[x1 + 1] as u32) * w10
                    + (row1[x0 + 1] as u32) * w01
                    + (row1[x1 + 1] as u32) * w11;
                let b = (row0[x0] as u32) * w00
                    + (row0[x1] as u32) * w10
                    + (row1[x0] as u32) * w01
                    + (row1[x1] as u32) * w11;
                out_row[o] = ((r + 32768) >> 16) as u8;
                out_row[o + 1] = ((g + 32768) >> 16) as u8;
                out_row[o + 2] = ((b + 32768) >> 16) as u8;
            }
        }
    }

    let mut jpeg = Vec::with_capacity(dw * dh / 4);
    Encoder::new(&mut jpeg, quality)
        .encode(&rgb, dw as u16, dh as u16, ColorType::Rgb)
        .ok()?;
    let mut out = String::with_capacity(JPEG_PREFIX.len() + jpeg.len().div_ceil(3) * 4);
    out.push_str(JPEG_PREFIX);
    STANDARD.encode_string(&jpeg, &mut out);
    Some(out)
}

