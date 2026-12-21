//! Zero-regex byte-level UTF-8 SSE stream parser.
//! Enforces the 1 MiB response budget, strict fatal UTF-8 across chunk boundaries,
//! split CRLF handling, `event: error`, and `[DONE]` termination.

use crate::lang::t;

const MAX_BYTES: usize = 1024 * 1024;

pub struct SseState {
    size: usize,
    utf8_tail: [u8; 4],
    utf8_tail_len: usize,
    partial: String,
    data: String,
    last_cr: bool,
}

impl Default for SseState {
    fn default() -> Self {
        Self::new()
    }
}

impl SseState {
    pub fn new() -> Self {
        Self {
            size: 0,
            utf8_tail: [0; 4],
            utf8_tail_len: 0,
            partial: String::new(),
            data: String::new(),
            last_cr: false,
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Result<(Vec<String>, bool), &'static str> {
        self.size = self.size.saturating_add(chunk.len());
        if self.size > MAX_BYTES {
            return Err(t("The model response was too large.", "Svaret från AI:n var för stort."));
        }
        if chunk.is_empty() {
            return Ok((Vec::new(), false));
        }

        let mut combined = Vec::new();
        let bytes: &[u8] = if self.utf8_tail_len > 0 {
            combined.reserve(self.utf8_tail_len + chunk.len());
            combined.extend_from_slice(&self.utf8_tail[..self.utf8_tail_len]);
            combined.extend_from_slice(chunk);
            self.utf8_tail_len = 0;
            &combined
        } else {
            chunk
        };

        let text: &str = match std::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => {
                if e.error_len().is_some() {
                    return Err(t("The model sent an invalid response.", "AI:n skickade ett ogiltigt svar."));
                }
                let valid_up_to = e.valid_up_to();
                let rem = &bytes[valid_up_to..];
                if rem.len() > 3 {
                    return Err(t("The model sent an invalid response.", "AI:n skickade ett ogiltigt svar."));
                }
                self.utf8_tail[..rem.len()].copy_from_slice(rem);
                self.utf8_tail_len = rem.len();
                // SAFETY: valid_up_to is guaranteed valid UTF-8.
                unsafe { std::str::from_utf8_unchecked(&bytes[..valid_up_to]) }
            }
        };

        if text.is_empty() {
            return Ok((Vec::new(), false));
        }

        let mut slice = text;
        if self.last_cr && slice.starts_with('\n') {
            slice = &slice[1..];
        }
        self.last_cr = slice.ends_with('\r');

        let mut events = Vec::new();
        let raw = slice.as_bytes();
        let mut start = 0usize;
        let mut i = 0usize;
        while i < raw.len() {
            let b = raw[i];
            if b == b'\n' || b == b'\r' {
                let seg = &slice[start..i];
                let line_owned: String;
                let line: &str = if self.partial.is_empty() {
                    seg
                } else {
                    self.partial.push_str(seg);
                    line_owned = std::mem::take(&mut self.partial);
                    &line_owned
                };

                if b == b'\r' && i + 1 < raw.len() && raw[i + 1] == b'\n' {
                    i += 2;
                } else {
                    i += 1;
                }
                start = i;

                if let Some(rest) = line.strip_prefix("data:") {
                    self.data.push('\n');
                    self.data
                        .push_str(rest.strip_prefix(' ').unwrap_or(rest));
                } else if line == "data" {
                    self.data.push('\n');
                } else if is_event_error(line) {
                    return Err(t("The model stream failed.", "Svaret från AI:n bröts."));
                } else if line.is_empty() && !self.data.is_empty() {
                    if self.data.trim() == "[DONE]" {
                        self.data.clear();
                        return Ok((events, true));
                    }
                    events.push(std::mem::take(&mut self.data));
                }
            } else {
                i += 1;
            }
        }
        if start < slice.len() {
            self.partial.push_str(&slice[start..]);
        }
        Ok((events, false))
    }
}

#[inline]
fn is_event_error(line: &str) -> bool {
    if line.len() < 11 {
        return false;
    }
    if !line.as_bytes()[..6].eq_ignore_ascii_case(b"event:") {
        return false;
    }
    line[6..].trim().eq_ignore_ascii_case("error")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_split_utf8_and_crlf() {
        let mut s = SseState::new();
        let full = "data: {\"t\":\"日\"}\r\n\r\ndata: [DONE]\r\n\r\n".as_bytes();
        let mut all = Vec::new();
        let mut ended = false;
        for b in full.chunks(2) {
            let (evs, done) = s.feed(b).unwrap();
            all.extend(evs);
            if done {
                ended = true;
                break;
            }
        }
        assert!(ended);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].trim(), "{\"t\":\"日\"}");
    }

    #[test]
    fn rejects_invalid_utf8_and_error_event() {
        let mut s = SseState::new();
        assert!(s.feed(&[0xff, 0xfe]).is_err());
        let mut s2 = SseState::new();
        assert_eq!(
            s2.feed(b"event: error\n").unwrap_err(),
            "The model stream failed."
        );
    }
}
