// Part 17: Spoken & typed numbered selection parser (English & Swedish, 1..=48)
// Exact port of app/controls/numbers.js `numberCommand`.
use crate::commands::spoken;

const LIMIT: i32 = 48;

fn en_word_index(value: &str) -> i32 {
    const BASE: [&str; 20] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen",
        "nineteen",
    ];
    if let Some(pos) = BASE.iter().position(|&w| w == value) {
        return pos as i32;
    }
    for (ti, tens) in ["twenty", "thirty", "forty"].iter().enumerate() {
        let base = 20 + (ti as i32) * 10;
        if value == *tens {
            return base;
        }
        if let Some(rest) = value.strip_prefix(tens).and_then(|r| r.strip_prefix(' ')) {
            if let Some(one) = BASE[1..10].iter().position(|&w| w == rest) {
                return base + (one as i32) + 1;
            }
        }
    }
    -1
}

fn sv_word_index(value: &str) -> i32 {
    const BASE: [&str; 20] = [
        "noll", "ett", "två", "tre", "fyra", "fem", "sex", "sju", "åtta", "nio", "tio", "elva",
        "tolv", "tretton", "fjorton", "femton", "sexton", "sjutton", "arton", "nitton",
    ];
    if let Some(pos) = BASE.iter().position(|&w| w == value) {
        return pos as i32;
    }
    for (ti, tens) in ["tjugo", "trettio", "fyrtio"].iter().enumerate() {
        let base = 20 + (ti as i32) * 10;
        if value == *tens {
            return base;
        }
        if let Some(rest) = value.strip_prefix(tens) {
            if let Some(one) = BASE[1..10].iter().position(|&w| w == rest) {
                return base + (one as i32) + 1;
            }
        }
    }
    -1
}

fn parse_digit_1_99(value: &str) -> Option<i32> {
    let b = value.as_bytes();
    if b.is_empty() || b.len() > 2 || !(b'1'..=b'9').contains(&b[0]) {
        return None;
    }
    if b.len() == 2 && !b[1].is_ascii_digit() {
        return None;
    }
    value.parse::<i32>().ok()
}

fn selection_en(value: &str) -> i32 {
    let idx = parse_digit_1_99(value).unwrap_or_else(|| en_word_index(value));
    if idx > 0 && idx <= LIMIT {
        idx
    } else {
        0
    }
}

fn selection_sv(value: &str) -> i32 {
    let idx = parse_digit_1_99(value).unwrap_or_else(|| sv_word_index(value));
    if idx > 0 && idx <= LIMIT {
        idx
    } else {
        0
    }
}

pub enum NumberCmd {
    Show,
    Hide,
    Index(i32), // 0 = reserved malformed selection, 1..=48 = valid selection
}

pub fn number_command(input: &str, active: bool, language: &str) -> Option<NumberCmd> {
    let text = spoken(input);
    let swedish = language == "auto" || language == "sv";

    if swedish {
        if matches!(text.as_str(), "visa nummer" | "visa numren" | "visa nummerna") {
            return Some(NumberCmd::Show);
        }
        if matches!(
            text.as_str(),
            "dölj nummer" | "dölj numren" | "dölj nummerna" | "göm nummer" | "göm numren" | "göm nummerna"
        ) {
            return Some(NumberCmd::Hide);
        }
        if let Some(rest) = text.strip_prefix("klicka ") {
            let after_pa = rest.strip_prefix("på ").unwrap_or(rest);
            let target = after_pa.strip_prefix("nummer ").unwrap_or(after_pa);
            if !target.is_empty() {
                let compact: String = target
                    .chars()
                    .filter(|&c| c != '-' && !c.is_whitespace())
                    .collect();
                let idx = selection_sv(target);
                let idx = if idx != 0 { idx } else { selection_sv(&compact) };
                if idx != 0 {
                    return Some(NumberCmd::Index(idx));
                }
                if active {
                    return Some(NumberCmd::Index(0));
                }
            }
        }
        if active && text == "klicka" {
            return Some(NumberCmd::Index(0));
        }
    }

    if text == "show numbers" || text == "show the numbers" {
        return Some(NumberCmd::Show);
    }
    if text == "hide numbers" || text == "hide the numbers" {
        return Some(NumberCmd::Hide);
    }

    let Some(rest) = text.strip_prefix("click ") else {
        return if active && text == "click" {
            Some(NumberCmd::Index(0))
        } else {
            None
        };
    };
    let tail = rest.strip_prefix("number ").unwrap_or(rest);
    if tail.is_empty() {
        return if active {
            Some(NumberCmd::Index(0))
        } else {
            None
        };
    }

    let value = tail.replace('-', " ");
    let idx = selection_en(&value);
    if idx != 0 {
        return Some(NumberCmd::Index(idx));
    }

    let first_word = value.split(' ').next().unwrap_or("");
    let starts_num_like = rest.starts_with("number")
        && rest.as_bytes().get(6).is_none_or(|&b| !b.is_ascii_alphanumeric() && b != b'_')
        || rest.as_bytes().first().is_some_and(|&b| {
            b.is_ascii_digit()
                || (matches!(b, b'+' | b'-' | b'#')
                    && rest.as_bytes().get(1).is_some_and(|c| c.is_ascii_digit()))
        })
        || matches!(
            rest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or(""),
            "fifty" | "sixty" | "seventy" | "eighty" | "ninety"
        );

    if active || starts_num_like || en_word_index(first_word) >= 0 {
        return Some(NumberCmd::Index(0));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_en_and_sv_numbers() {
        assert!(matches!(
            number_command("Show the numbers", false, "auto"),
            Some(NumberCmd::Show)
        ));
        assert!(matches!(
            number_command("click twenty-three", false, "en"),
            Some(NumberCmd::Index(23))
        ));
        assert!(matches!(
            number_command("klicka på nummer fyrtioåtta", false, "sv"),
            Some(NumberCmd::Index(48))
        ));
        assert!(matches!(
            number_command("click fifty", false, "en"),
            Some(NumberCmd::Index(0))
        ));
    }
}
