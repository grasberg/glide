// Part 12: Security-critical approval text visibility (hidden/BiDi/control char
// revelation), key chord formatting, and voice approval answer matching.
use regex::Regex;
use std::fmt::Write as _;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

struct ApprovalRegexes {
    hidden: Regex,
    ext_picto_end: Regex,
    non_word: Regex,
}

fn approval_regexes() -> &'static ApprovalRegexes {
    static RE: OnceLock<ApprovalRegexes> = OnceLock::new();
    RE.get_or_init(|| ApprovalRegexes {
        // Matches [\p{Cc}\p{Cf}\p{Zl}\p{Zp}\u{115F}\u{1160}\u{3164}\u{FFA0}]
        hidden: Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\u{115F}\u{1160}\u{3164}\u{FFA0}]").unwrap(),
        ext_picto_end: Regex::new(r"\p{Extended_Pictographic}\u{FE0F}?$").unwrap(),
        non_word: Regex::new(r"[^\p{L}\p{M}\p{N}]+").unwrap(),
    })
}

/// Reveal all line breaks, tabs, and hidden Unicode control/format/filler characters
/// identically to app/controls/question.js `visible(text)`.
pub fn visible(text: &str) -> String {
    // Pass 1: normalize \r\n, \r, \n -> "↵\n" and \t -> "⇥".
    let mut normalized = String::with_capacity(text.len() + 16);
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut start = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' || b == b'\n' || b == b'\t' {
            normalized.push_str(&text[start..i]);
            if b == b'\t' {
                normalized.push('⇥');
                i += 1;
            } else {
                normalized.push_str("↵\n");
                if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            start = i;
        } else {
            i += 1;
        }
    }
    normalized.push_str(&text[start..]);

    let re = approval_regexes();
    if !re.hidden.is_match(&normalized) {
        return normalized;
    }

    let mut out = String::with_capacity(normalized.len() + 16);
    let mut last = 0usize;
    for m in re.hidden.find_iter(&normalized) {
        out.push_str(&normalized[last..m.start()]);
        let s = m.as_str();
        let ch = s.chars().next().unwrap();
        if ch == '\n' {
            out.push('\n');
        } else if ch == '\u{200D}' && re.ext_picto_end.is_match(&normalized[..m.start()]) {
            out.push('\u{200D}');
        } else {
            let _ = write!(out, "[U+{:04X}]", ch as u32);
        }
        last = m.end();
    }
    out.push_str(&normalized[last..]);
    out
}

pub fn key_names(chord: &str) -> String {
    let mut out = String::with_capacity(chord.len() + 16);
    for (i, key) in chord.split('+').enumerate() {
        if i > 0 {
            out.push_str(" + ");
        }
        match key {
            "primary" => out.push_str("Ctrl"),
            "meta" => out.push_str("Win"),
            "enter" => out.push_str("Enter"),
            "pageup" => out.push_str("Page Up"),
            "pagedown" => out.push_str("Page Down"),
            other => {
                let mut chars = other.chars();
                if let Some(first) = chars.next() {
                    for uc in first.to_uppercase() {
                        out.push(uc);
                    }
                    out.push_str(chars.as_str());
                }
            }
        }
    }
    out
}

fn bare_answer(text: &str) -> String {
    let nfkc: String = text.nfkc().collect();
    let lower = nfkc.to_lowercase();
    let stripped: String = lower
        .chars()
        .filter(|&c| c != '\'' && c != '\u{2019}')
        .collect();
    approval_regexes()
        .non_word
        .replace_all(&stripped, " ")
        .trim()
        .to_string()
}

/// Returns Some(true) for allow, Some(false) for refusal, None for unrecognized.
pub fn spoken_answer(text: &str, yes: &str, no: &str) -> Option<bool> {
    let said = bare_answer(text);
    if said.is_empty() {
        return None;
    }
    let no_bare = bare_answer(no);
    if said == no_bare
        || matches!(
            said.as_str(),
            "no" | "cancel" | "stop" | "dont" | "no thanks" | "dont do it"
        )
    {
        return Some(false);
    }
    if said == bare_answer(yes) || said == "allow" {
        Some(true)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_reveals_hidden_and_keeps_emoji_zwj() {
        assert_eq!(visible("a\tb\r\nc"), "a⇥b↵\nc");
        assert_eq!(visible("hi\u{202E}bye"), "hi[U+202E]bye");
        assert_eq!(visible("👩\u{200D}💻"), "👩\u{200D}💻");
        assert_eq!(visible("a\u{200D}b"), "a[U+200D]b");
    }

    #[test]
    fn spoken_answer_whole_word_matching() {
        assert_eq!(spoken_answer("Allow!", "Allow", "Cancel"), Some(true));
        assert_eq!(spoken_answer("Don’t pay", "Allow", "Don’t pay"), Some(false));
        assert_eq!(spoken_answer("please allow now", "Allow", "Cancel"), None);
    }
}
