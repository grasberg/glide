// Part 12: Security-critical approval text visibility (hidden/BiDi/control char
// revelation), key chord formatting, and voice approval answer matching.
use crate::commands::FOR_SOUND;
use crate::lang::Said;
use crate::said;
use regex::Regex;
use std::fmt::Write as _;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

struct ApprovalRegexes {
    hidden: Regex,
    ext_picto_end: Regex,
}

fn approval_regexes() -> &'static ApprovalRegexes {
    static RE: OnceLock<ApprovalRegexes> = OnceLock::new();
    RE.get_or_init(|| ApprovalRegexes {
        // Matches [\p{Cc}\p{Cf}\p{Zl}\p{Zp}] plus invisible fillers/selectors (keep U+FE0F for emoji).
        hidden: Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\u{034F}\u{115F}\u{1160}\u{17B4}\u{17B5}\u{2800}\u{3164}\u{FE00}-\u{FE0E}\u{FFA0}\u{E0100}-\u{E01EF}]").unwrap(),
        ext_picto_end: Regex::new(r"\p{Extended_Pictographic}\u{FE0F}?$").unwrap(),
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
        } else if ch == '\u{200D}'
            && {
                let before_start = normalized[..m.start()]
                    .char_indices()
                    .rev()
                    .nth(3)
                    .map_or(0, |(idx, _)| idx);
                re.ext_picto_end.is_match(&normalized[before_start..m.start()])
                    && normalized[m.end()..]
                        .chars()
                        .next()
                        .is_some_and(|next| {
                            let mut buf = [0u8; 4];
                            re.ext_picto_end.is_match(next.encode_utf8(&mut buf))
                        })
            }
        {
            out.push('\u{200D}');
        } else {
            let _ = write!(out, "[U+{:04X}]", ch as u32);
        }
        last = m.end();
    }
    out.push_str(&normalized[last..]);
    out
}

/// What the keys are called, for a person. Those for sound only have a picture on them.
pub fn key_names(chord: &str) -> Said {
    if let Some((.., english, swedish)) = FOR_SOUND.iter().find(|(key, ..)| *key == chord) {
        return said!("{english}", "{swedish}");
    }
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
    said!("{out}", "{out}")
}

/// What someone answers aloud to a question: a plain yes or no. `None` when they say more
/// than that. No voice can approve anything (ASK-1).
pub fn spoken_answer(text: &str) -> Option<bool> {
    let lower = text.nfkc().collect::<String>().to_lowercase().replace(['’', '\''], "");
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let has = |some: &[&str]| words.iter().any(|w| some.contains(w));
    const NO: [&str; 11] = ["nej", "nä", "nix", "inte", "no", "nope", "not", "dont", "cancel", "avbryt", "aldrig"];
    const YES: [&str; 18] = [
        "ja", "japp", "jo", "jodå", "javisst", "visst", "absolut", "ok", "okej", "okay", "yes", "yeah", "yep", "sure", "allow", "tillåt",
        "godkänn", "approve",
    ];
    // What the question may be about, and small words around it.
    const DO: [&str; 22] = [
        "gör", "do", "go", "skicka", "send", "sänd", "ta", "bort", "radera", "delete", "remove", "kör", "run", "betala", "pay", "flytta",
        "move", "installera", "install", "acceptera", "accept", "ahead",
    ];
    const SMALL: [&str; 16] = [
        "det", "den", "de", "it", "that", "this", "them", "nu", "now", "tack", "thanks", "please", "snälla", "du", "bara", "då",
    ];
    // “Ja, skicka mejlet.” It allows nothing, so little is lost if they meant more by it. But
    // “ja, stoppa det” is no yes.
    const SURELY: [&str; 13] =
        ["ja", "japp", "jo", "jodå", "javisst", "absolut", "yes", "yeah", "yep", "allow", "tillåt", "godkänn", "approve"];
    const BUT: [&str; 25] = [
        "men", "but", "fast", "först", "first", "vänta", "wait", "istället", "stället", "instead", "stopp", "stop", "stoppa", "stanna",
        "sluta", "strunta", "glöm", "låt", "hoppa", "never", "forget", "skip", "ändra", "byt", "change",
    ];
    let begins_with_yes = match words.first() {
        Some(first) if SURELY.contains(first) => true,
        // “Okej, skicka mejlet.” Without what to do it says nothing: “okej, strunta i det”.
        Some(first) => YES.contains(first) && words.get(1).is_some_and(|w| DO.contains(w)),
        None => false,
    };
    if begins_with_yes
        && !has(&NO)
        && !has(&BUT)
        && !has(&["till", "to"])
    {
        return Some(true);
    }
    if !words.iter().all(|w| NO.contains(w) || YES.contains(w) || DO.contains(w) || SMALL.contains(w)) {
        return None;
    }
    if has(&NO) {
        return Some(false);
    }
    (has(&YES) || has(&DO)).then_some(true)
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
    fn keys_have_names_that_a_person_knows() {
        assert_eq!(key_names("primary+shift+t"), said!("Ctrl + Shift + T", "Ctrl + Shift + T"));
        assert_eq!(key_names("pagedown"), said!("Page Down", "Page Down"));
        assert_eq!(key_names("volumeup"), said!("Volume Up", "Volym upp"));
    }

    #[test]
    fn spoken_answer_whole_word_matching() {
        for yes in ["Ja, skicka mejlet", "Ja, det är rätt", "Okej, gör så", "Okay, send the email", "Allow!", "Ja, skicka", "Ja!", "Ja, gör det.", "okej", "Yes, please do it", "Tillåt", "Skicka den nu, tack"] {
            assert_eq!(spoken_answer(yes), Some(true), "{yes}");
        }
        for no in ["Ja, nej, gör det inte", "Don’t pay", "Nej", "Nej tack", "Gör det inte", "No, don't send it", "Avbryt"] {
            assert_eq!(spoken_answer(no), Some(false), "{no}");
        }
        // Something new, and not an answer.
        for else_ in ["Okej, vad är klockan?", "Okej, stopp", "Okay, stop", "Ja, stoppa det", "Okej, strunta i det", "Okay, never mind", "Ok, glöm det", "Ja, ändra rubriken"] {
            assert_eq!(spoken_answer(else_), None, "{else_}");
        }
        for else_ in ["Ok, skicka inte mejlet", "Nej, skicka den till Karin", "Ja, men ändra rubriken först", "Okej, ta Karin i stället", "Skicka mejlet", "Vad är klockan?", "det", ""] {
            assert_eq!(spoken_answer(else_), None, "{else_}");
        }
    }
}
