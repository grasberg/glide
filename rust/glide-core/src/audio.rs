// Part 2: Audio DSP (PCM16 energy VAD, dB loudness meter, single-pass streaming WAV+Base64 data URL).
use base64::engine::general_purpose::STANDARD;
use base64::Engine;

const WAV_PREFIX: &[u8] = b"data:audio/wav;base64,";

/// Compute sum of squares for little-endian signed 16-bit PCM samples.
#[inline]
pub fn pcm16_power(data: &[u8]) -> (u64, usize) {
    let mut power: u64 = 0;
    let chunks = data.as_chunks::<2>().0;
    let count = chunks.len();
    for pair in chunks {
        let s = i16::from_le_bytes(*pair) as i64;
        power += (s * s) as u64;
    }
    (power, count)
}

#[inline]
pub fn is_loud(data: &[u8]) -> bool {
    let (power, count) = pcm16_power(data);
    power > (count as u64) * (380u64 * 380u64)
}

#[inline]
pub fn measure_audio(data: &[u8]) -> (f64, f64) {
    let (power, count) = pcm16_power(data);
    let mean = if count > 0 {
        (power as f64) / (count as f64)
    } else {
        0.0
    };
    let db = 10.0 * (mean / 1_073_741_824.0 + 1e-9).log10();
    let level = ((db + 52.0) / 36.0).clamp(0.0, 1.0);
    (mean, level)
}

#[inline]
fn build_wav_header(data_len: u32, rate: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(data_len.wrapping_add(36)).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&1u16.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate.wrapping_mul(2)).to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_len.to_le_bytes());
    h
}

/// Encode header + PCM slices directly into a single pre-sized `data:audio/wav;base64,...` String
/// with ZERO intermediate buffer concatenation (streams 3-byte aligned chunks directly into output).
pub fn encode_wave_slices(slices: &[&[u8]], rate: u32) -> String {
    let total_data: usize = slices.iter().map(|s| s.len()).sum();
    let header = build_wav_header(total_data as u32, rate);
    let raw_len = 44 + total_data;
    let b64_len = raw_len.div_ceil(3) * 4;

    let mut out = vec![0u8; WAV_PREFIX.len() + b64_len];
    out[..WAV_PREFIX.len()].copy_from_slice(WAV_PREFIX);
    let mut pos = WAV_PREFIX.len();

    let mut rem = [0u8; 3];
    let mut rem_len = 0usize;

    let mut feed = |mut chunk: &[u8]| {
        if rem_len > 0 {
            let need = 3 - rem_len;
            if chunk.len() < need {
                rem[rem_len..rem_len + chunk.len()].copy_from_slice(chunk);
                rem_len += chunk.len();
                return;
            }
            rem[rem_len..3].copy_from_slice(&chunk[..need]);
            let written = STANDARD
                .encode_slice(rem, &mut out[pos..pos + 4])
                .unwrap();
            pos += written;
            rem_len = 0;
            chunk = &chunk[need..];
        }
        let aligned = (chunk.len() / 3) * 3;
        if aligned > 0 {
            let written = STANDARD
                .encode_slice(&chunk[..aligned], &mut out[pos..])
                .unwrap();
            pos += written;
        }
        let tail = &chunk[aligned..];
        if !tail.is_empty() {
            rem[..tail.len()].copy_from_slice(tail);
            rem_len = tail.len();
        }
    };

    feed(&header);
    for s in slices {
        if !s.is_empty() {
            feed(s);
        }
    }
    if rem_len > 0 {
        let written = STANDARD
            .encode_slice(&rem[..rem_len], &mut out[pos..])
            .unwrap();
        pos += written;
    }
    out.truncate(pos);
    // SAFETY: WAV_PREFIX and base64 output are strictly ASCII.
    unsafe { String::from_utf8_unchecked(out) }
}

/// Encode header + PCM slices directly into a raw WAV `Vec<u8>` (ideal for Whisper HTTP upload).
pub fn encode_wave_bytes(slices: &[&[u8]], rate: u32) -> Vec<u8> {
    let total_data: usize = slices.iter().map(|s| s.len()).sum();
    let header = build_wav_header(total_data as u32, rate);
    let mut out = Vec::with_capacity(44 + total_data);
    out.extend_from_slice(&header);
    for s in slices {
        out.extend_from_slice(s);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_wave_matches_concatenated() {
        let a = vec![1u8, 2, 3, 4, 5];
        let b = vec![6u8, 7, 8, 9, 10, 11, 12];
        let combined = [a.as_slice(), b.as_slice()].concat();
        assert_eq!(
            encode_wave_slices(&[&a, &b], 24000),
            encode_wave_slices(&[&combined], 24000),
        );
    }
}
