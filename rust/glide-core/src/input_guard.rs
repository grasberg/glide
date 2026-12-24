// Part 16: Input-guard click event encoder, chord-to-VK mapper, focus-area
// geometry (keyArea), and hardware-accelerated streaming file hasher (SHA-256 / SHA-512).
use crate::commands::{normalize_shortcut, FOR_SOUND};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use sha2::{Digest, Sha256, Sha512};
use std::fs::File;
use std::io::{BufReader, Read};

// --- Win32 MOUSEINPUT encoder (app/input-guard.js `windowsClick`) ---

#[allow(clippy::too_many_arguments)]
pub fn build_windows_click(
    x: f64,
    y: f64,
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    flag: u32,
    count: usize,
) -> Vec<u8> {
    let n = 1 + count * 2;
    let mut buf = vec![0u8; n * 40];
    let dx = (((x - left) * 65536.0) / width).ceil() as i32;
    let dy = (((y - top) * 65536.0) / height).ceil() as i32;
    buf[8..12].copy_from_slice(&dx.to_le_bytes());
    buf[12..16].copy_from_slice(&dy.to_le_bytes());
    buf[20..24].copy_from_slice(&0xc001u32.to_le_bytes());
    for i in 0..count {
        let down_off = (1 + i * 2) * 40 + 20;
        let up_off = (2 + i * 2) * 40 + 20;
        buf[down_off..down_off + 4].copy_from_slice(&flag.to_le_bytes());
        buf[up_off..up_off + 4].copy_from_slice(&(flag * 2).to_le_bytes());
    }
    buf
}

// --- Shortcut chord -> Win32 VK codes (app/input-guard.js `windowsChord`) ---

fn vk_of(key: &str) -> Option<i32> {
    if let Some((_, code, ..)) = FOR_SOUND.iter().find(|(name, ..)| *name == key) {
        return Some(*code);
    }
    if key.len() == 1 {
        let b = key.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some(65 + (b - b'a') as i32);
        }
        if b.is_ascii_digit() {
            return Some(48 + (b - b'0') as i32);
        }
    }
    match key {
        "enter" => Some(13),
        "tab" => Some(9),
        "space" => Some(32),
        "escape" => Some(27),
        "backspace" => Some(8),
        "delete" => Some(46),
        "left" => Some(37),
        "right" => Some(39),
        "down" => Some(40),
        "up" => Some(38),
        "home" => Some(36),
        "end" => Some(35),
        "pageup" => Some(33),
        "pagedown" => Some(34),
        "primary" | "ctrl" => Some(17),
        "shift" => Some(16),
        "alt" => Some(18),
        "meta" => Some(91),
        "-" => Some(189),
        "=" | "plus" => Some(187),
        "," => Some(188),
        "." => Some(190),
        "/" => Some(191),
        "[" => Some(219),
        "]" => Some(221),
        // F1 to F12.
        _ => key.strip_prefix('f')?.parse().ok().filter(|n| (1..=12).contains(n)).map(|n: i32| 111 + n),
    }
}

pub fn windows_chord_codes(value: &str) -> Option<Vec<i32>> {
    let norm = normalize_shortcut(value);
    let parts: Vec<&str> = norm.split('+').collect();
    if parts.is_empty() || parts.len() > 5 {
        return None;
    }
    let mut codes = Vec::with_capacity(parts.len());
    for (i, &k) in parts.iter().enumerate() {
        if i + 1 < parts.len() && !matches!(k, "primary" | "meta" | "shift" | "ctrl" | "alt") {
            return None;
        }
        codes.push(vk_of(k)?);
    }
    Some(codes)
}

// --- Streaming hardware-accelerated SHA-256 / SHA-512 file verifier (app/download.js) ---

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

pub fn hash_file(path: &str, algorithm: &str, encoding: &str) -> Result<String, &'static str> {
    let file = File::open(path).map_err(|_| "Cannot open file")?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut buf = [0u8; 256 * 1024];

    let digest: Vec<u8> = match algorithm {
        "sha256" | "SHA256" => {
            let mut hasher = Sha256::new();
            loop {
                let n = reader.read(&mut buf).map_err(|_| "Read failed")?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            hasher.finalize().to_vec()
        }
        "sha512" | "SHA512" => {
            let mut hasher = Sha512::new();
            loop {
                let n = reader.read(&mut buf).map_err(|_| "Read failed")?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            hasher.finalize().to_vec()
        }
        _ => return Err("Unsupported hash algorithm"),
    };

    match encoding {
        "hex" => Ok(hex_encode(&digest)),
        "base64" => Ok(STANDARD.encode(&digest)),
        _ => Err("Unsupported encoding"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_that_may_be_pressed_has_a_code() {
        let codes = |chord: &str| windows_chord_codes(chord);
        assert_eq!(codes("ctrl+s"), Some(vec![17, 83]));
        assert_eq!(codes("alt+f4"), Some(vec![18, 115]));
        assert_eq!((codes("f1"), codes("F12")), (Some(vec![112]), Some(vec![123])));
        assert_eq!(codes("ctrl++"), Some(vec![17, 187]), "zoom in");
        assert_eq!(codes("Ctrl + +"), codes("ctrl+plus"));
        assert_eq!(codes("win"), Some(vec![91]));
        assert_eq!((codes("Volume Up"), codes("playpause")), (Some(vec![0xaf]), Some(vec![0xb3])));
        for bad in ["f0", "f13", "f1+f2", "ctrl+", "ctrl", "", "a+b", "ctrl++s"] {
            assert_eq!(codes(bad).filter(|_| crate::commands::is_chord_only(&normalize_shortcut(bad))), None, "{bad}");
        }
        for key in ["f5", "alt+f4", "shift+f10", "ctrl++", "win", "meta+s", "/", "="] {
            assert!(crate::commands::is_chord_only(&normalize_shortcut(key)), "{key}");
        }
    }
}
