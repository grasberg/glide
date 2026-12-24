//! Whether a name on the screen is what someone means by a few words. An AI
//! writes what it reads in a picture, which is seldom letter by letter what an
//! app calls the thing.

/// Words for what kind of thing it is, which are rarely part of its name.
const KINDS: [&str; 42] = [
    "knapp", "knappen", "button", "ikon", "ikonen", "icon", "länk", "länken", "link", "flik", "fliken", "tab", "fält",
    "fältet", "field", "ruta", "rutan", "box", "textruta", "textrutan", "textfält", "textfältet", "meny", "menyn", "menu",
    "menyval", "menyvalet", "item", "kryssruta", "kryssrutan", "checkbox", "reglage", "reglaget", "toggle", "switch", "rad",
    "raden", "row", "the", "input", "dropdown", "listan",
];

/// The same, when Swedish writes it together with the name: “Sökrutan”.
const ENDINGS: [&str; 13] = [
    "knappen", "knapp", "ikonen", "ikon", "symbolen", "symbol", "fliken", "länken", "menyn", "rutan", "ruta", "fältet", "fält",
];

fn is_shortcut(text: &str) -> bool {
    const FIRST: [&str; 8] = ["ctrl", "alt", "alt gr", "shift", "skift", "win", "windows", "cmd"];
    let f_key = |t: &str| t.strip_prefix('f').is_some_and(|n| n.parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)));
    f_key(text) || text.split_once('+').is_some_and(|(first, rest)| FIRST.contains(&first.trim()) && !rest.is_empty())
}

/// The same words, however they are spaced and with whatever dashes and quotes,
/// without the shortcut or the dots after them.
pub fn plain(text: &str) -> String {
    parts(text).0
}

/// The same, and the number in brackets after it: how many there are, as in
/// “Inkorg (3)”, or which one it is, as in “faktura (2)”.
fn parts(text: &str) -> (String, Option<String>) {
    // In older menus the shortcut comes after a tab.
    let text = text.split('\t').next().unwrap_or(text);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // “&Arkiv” has its shortcut letter marked, and “&&” is one of them.
            '&' if chars.peek().is_some_and(|next| next.is_alphanumeric()) => {}
            '&' if chars.next_if_eq(&'&').is_some() => out.push('&'),
            '’' | '‘' | '´' | '`' => out.push('\''),
            '“' | '”' | '„' | '«' | '»' => out.push('"'),
            '–' | '—' | '−' | '‑' => out.push('-'),
            // Nobody sees these.
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}' | '\u{feff}' | '\u{ad}' => {}
            c if c.is_whitespace() => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            c => out.extend(c.to_lowercase()),
        }
    }
    let mut out = out.trim().trim_matches('"').to_string();
    let mut number = None;
    // “Spara (Ctrl+S)”, “Kopiera Ctrl+C” and “Inkorg (3)”.
    if let Some(at) = out.rfind(" (").filter(|_| out.ends_with(')')) {
        let inside = &out[at + 2..out.len() - 1];
        let counts = inside.chars().all(|c| c.is_ascii_digit());
        if is_shortcut(inside) || counts {
            number = Some(inside.to_string()).filter(|n| counts && !n.is_empty());
            out.truncate(at);
        }
    } else if let Some(at) = out.rfind(' ').filter(|at| is_shortcut(&out[at + 1..])) {
        out.truncate(at);
    }
    (out.trim_end_matches(['…', '.', ':', '*', ' ']).to_string(), number)
}

/// All of a name, with the number in brackets.
pub fn whole(text: &str) -> String {
    match parts(text) {
        (words, Some(number)) => format!("{words} ({number})"),
        (words, None) => words,
    }
}

/// The numbers in a text. Nobody means 2024 by 2025.
pub fn numbers_in(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_ascii_digit()).filter(|n| !n.is_empty()).collect()
}

/// Whether the end of it is cut off, as in “Kvartalsrapport för fö…”.
fn is_cut(text: &str) -> bool {
    let text = text.trim_end_matches(['"', '”', ' ']);
    text.ends_with('…') || text.ends_with("...")
}

fn letters(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn words_of(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect()
}

/// “Skicka” in “Skicka-knappen”, “Skickaknappen” and “the Send button”.
pub fn without_kind(text: &str) -> &str {
    let is_kind = |word: &&str| KINDS.contains(word);
    let words = words_of(text);
    let first = words.iter().position(|w| !is_kind(w));
    let last = words.iter().rposition(|w| !is_kind(w));
    let (Some(first), Some(last)) = (first, last) else { return text };
    let start = words[first].as_ptr() as usize - text.as_ptr() as usize;
    let end = words[last].as_ptr() as usize - text.as_ptr() as usize + words[last].len();
    let named = ENDINGS.iter().find_map(|kind| words[last].strip_suffix(kind)).filter(|name| name.chars().count() >= 3);
    // Keep what belongs to the name but is no letter, such as “C++”.
    let end = match named {
        Some(name) => end - words[last].len() + name.len(),
        None if last == words.len() - 1 => text.len(),
        None => end,
    };
    let start = if first == 0 { 0 } else { start };
    text[start..end].trim()
}

/// What people and an AI call a box to tick. It seldom stands on the screen.
const BOXES: [&str; 13] = [
    "kryssrutan", "kryssruta", "checkbox", "check box", "tick box", "tickbox", "radioknappen", "radioknapp", "radio button",
    "alternativknappen", "alternativknapp", "bockrutan", "bockruta",
];

/// What else is said about a box to tick: “karin ek” in “kryssrutan för Karin Ek”, and nothing
/// in “checkbox”. `None` when the words don't say that it's one.
pub fn about_a_box(words: &str) -> Option<String> {
    BOXES.iter().find_map(|kind| without(words, kind))
}

/// Whether the name of a box only tells what it's for, as “Markera konversationen” does. Then
/// nobody asks for it by that.
pub fn says_nothing(name: &str) -> bool {
    const CHOOSE: [&str; 9] = ["välj", "markera", "bocka", "select", "choose", "check", "mark", "toggle", "checkbox"];
    words_of(&plain(name)).first().is_none_or(|first| CHOOSE.contains(first))
}

/// Whether nothing can be read in a name. The signs in a font with pictures say nothing, but “+” and “−” do.
pub fn has_no_words(name: &str) -> bool {
    let is_a_picture = |c: char| matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{10ffff}' | '\u{200b}'..='\u{200f}' | '\u{fe0e}' | '\u{fe0f}');
    name.chars().all(|c| c.is_whitespace() || is_a_picture(c))
}

/// What stands beside a thing, when an AI says both: “karin ek” in “Redigera för Karin Ek”,
/// for a button that is called “Redigera”.
pub fn beside(words: &str, name: &str) -> Option<String> {
    without(words, &plain(name)).filter(|rest| rest.chars().count() >= 2)
}

/// The rest of the words, when they begin or end with a name.
fn without(words: &str, name: &str) -> Option<String> {
    const FOR: [&str; 18] = [
        "för", "på", "vid", "bredvid", "framför", "under", "om", "i", "till", "for", "of", "next to", "beside", "under", "about", "in", "on", "to",
    ];
    let asked = plain(words);
    let asked = asked.strip_prefix("the ").unwrap_or(&asked);
    if name.is_empty() {
        return None;
    }
    let rest = match begins(asked, name) {
        true => &asked[name.len()..],
        false => asked.strip_suffix(name).filter(|before| before.ends_with(|c: char| !c.is_alphanumeric()))?,
    };
    let rest = rest.trim_matches(|c: char| !c.is_alphanumeric());
    let about = |rest: &str| -> String {
        let after = FOR.iter().find_map(|word| rest.strip_prefix(word).filter(|rest| rest.starts_with(' '))).unwrap_or(rest);
        after.trim().to_string()
    };
    // “the button for Karin Ek”, without its name.
    let rest = about(rest);
    Some(about(without_kind(&rest)))
}

/// How unlike it is, when something is called what stands beside it, after what it does. “Ta bort
/// Karin Ek” is on her row. “Ta bort Budget 2027” is only a little like one for “Budget”.
pub fn named_after(name: &str, words: &str, whose: &str) -> Option<f64> {
    beside(name, words).filter(|rest| says_all_of(rest, whose)).and_then(|rest| unlike(whose, &rest))
}

/// Whether a longer text has the very words in it, as “Karin Ek (du)” has “Karin Ek”, and
/// “Karin Ekström” hasn't.
pub fn says_all_of(text: &str, words: &str) -> bool {
    let words = plain(words);
    !words.is_empty() && holds_words(&plain(text), &words)
}

/// `part` at the start of `text`, and not in the middle of a word.
fn begins(text: &str, part: &str) -> bool {
    text.strip_prefix(part).is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_alphanumeric()))
}

/// `part` somewhere in `text` as whole words.
fn holds_words(text: &str, part: &str) -> bool {
    text.match_indices(part).any(|(at, _)| {
        text[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric()) && begins(&text[at..], part)
    })
}

/// How many letters have to change to get from one text to the other, up to `most`.
pub fn distance(a: &str, b: &str, most: usize) -> Option<usize> {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > most {
        return None;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut before = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let next = (before + usize::from(x != y)).min(row[j] + 1).min(row[j + 1] + 1);
            before = std::mem::replace(&mut row[j + 1], next);
        }
        if row.iter().all(|&d| d > most) {
            return None;
        }
    }
    row.last().copied().filter(|&d| d <= most)
}

/// How many letters may be wrong before it's another word. In a short one every
/// letter counts: “Stäng” isn't “Sträng”.
pub fn slips(len: usize) -> usize {
    match len {
        0..=6 => 0,
        7..=11 => 1,
        _ => 2,
    }
}

/// The very same name, with every word and number.
pub const EXACT: f64 = 0.0;
/// From here on down it's the same name, only written in another way.
pub const SAME: f64 = 0.05;
/// And from here on down it's likely the same thing. Anything more unlike may be
/// something beside it, such as the row that a button belongs to.
pub const ALMOST: f64 = 0.45;

/// How unlike `name` is what `words` say, from 0 for the same name to 1. `None`
/// when it's something else.
pub fn unlike(words: &str, name: &str) -> Option<f64> {
    let ((asked, count), (has, its_count)) = (parts(words), parts(name));
    if asked.is_empty() || has.is_empty() {
        return None;
    }
    let unlike = if asked == has { EXACT } else { unlike_in_words(words, name, &asked, &has)? };
    // “faktura (2)” isn't “faktura (1).pdf”.
    let its = numbers_in(&has);
    let missing = |n: &str| !its.contains(&n);
    let another = numbers_in(&asked).into_iter().any(missing) || (its_count.is_none() && count.as_deref().is_some_and(missing));
    Some(match (&count, &its_count) {
        _ if another && !its.is_empty() => unlike.max(0.5),
        // It may be the same one with another number of new letters in it.
        (Some(a), Some(b)) if a != b => if unlike <= SAME { 0.2 } else { unlike.max(0.5) },
        (Some(_), None) | (None, Some(_)) => unlike.max(0.02),
        _ => unlike,
    })
}

/// Whether the name says more after the words: “Inkorg (3)” for “Inkorg”, and
/// “Spara som” for “Spara”.
pub fn goes_on(words: &str, name: &str) -> bool {
    let ((asked, count), (has, its_count)) = (parts(words), parts(name));
    match asked == has {
        true => count.is_none() && its_count.is_some(),
        false => !asked.is_empty() && begins(&has, &asked),
    }
}

/// The same without the numbers in brackets. `asked` and `has` are the two as `plain`.
fn unlike_in_words(words: &str, name: &str, asked: &str, has: &str) -> Option<f64> {
    let core = without_kind(asked);
    let (a, b) = (letters(core), letters(has));
    if core == has || (!a.is_empty() && a == b) {
        return Some(0.03);
    }
    if (is_cut(words) && core.chars().count() >= 4 && has.starts_with(core))
        || (is_cut(name) && has.chars().count() >= 4 && core.starts_with(has))
    {
        return Some(SAME);
    }
    if let Some(wrong) = distance(&a, &b, slips(a.chars().count())).filter(|_| numbers_in(core) == numbers_in(has)) {
        return Some(0.15 + 0.05 * wrong as f64);
    }
    let long = core.chars().count() >= 3;
    if begins(has, core) {
        return Some(0.25);
    }
    if long && has.starts_with(core) {
        return Some(0.35);
    }
    let (asked, named) = (words_of(core), words_of(has));
    let count = |words: &[&str]| words.iter().map(|w| w.chars().count()).sum::<usize>();
    let more: Vec<&str> = asked.iter().filter(|w| !named.contains(w)).copied().collect();
    // “Spara ändringar nu” for “Spara ändringar”, but not “Rapport – ta bort” for “Rapport”.
    if has.chars().count() >= 3 && begins(core, has) && count(&more) <= 4 {
        return Some(0.4);
    }
    if holds_words(has, core) {
        return Some(0.5);
    }
    if asked.len() >= 2 && more.is_empty() {
        return Some(0.55);
    }
    let shared: Vec<&str> = named.iter().filter(|w| asked.contains(w)).copied().collect();
    let most_of = |all: &[&str]| count(&shared) * 10 >= count(all) * 6;
    (!shared.is_empty() && most_of(&asked) && most_of(&named)).then_some(0.6)
}

/// Pictures that nearly every app uses for the same thing. First what people and an
/// AI say that they see, or what it's for, and then what apps call the button.
const ICONS: &[(&[&str], &[&str])] = &[
    // On a calculator, it's a key.
    (&["x", "×", "✕"], &["stäng", "close", "stäng flik", "close tab", "multiplicera med", "multiply by", "multiplicera", "multiply", "gånger", "times"]),
    (&["kryss", "krysset", "cross", "close", "stäng"], &["stäng", "close", "stäng flik", "close tab"]),
    (&["+", "＋", "plus", "plustecken", "plus sign"], &["plus", "lägg till", "add", "ny flik", "new tab", "ny", "new", "zooma in", "zoom in"]),
    (&["-", "minus", "minustecken", "minus sign"], &["minus", "zooma ut", "zoom out", "minimera", "minimize"]),
    (&["kugghjul", "kugghjulet", "gear", "cog", "cogwheel", "settings", "inställningar"], &["inställningar", "settings"]),
    (&["förstoringsglas", "förstoringsglaset", "luppen", "magnifying glass", "magnifier", "search", "sök"], &["sök", "search"]),
    (&["hamburger", "hamburgermeny", "hamburgermenyn", "three lines", "tre streck"], &["meny", "menu", "huvudmeny", "main menu"]),
    (
        &["three dots", "tre punkter", "tre prickar", "ellipsis", "kebab", "more", "mer", "more options", "fler alternativ", "⋮", "…", "..."],
        &["mer", "more", "fler alternativ", "more options", "fler åtgärder", "more actions", "se mer", "visa mer", "inställningar med mera"],
    ),
    (&["back arrow", "left arrow", "bakåtpil", "bakåtpilen", "vänsterpil", "back", "tillbaka", "bakåt", "←"], &["tillbaka", "bakåt", "back", "föregående", "previous"]),
    (&["forward arrow", "right arrow", "framåtpil", "framåtpilen", "högerpil", "forward", "framåt", "→"], &["framåt", "forward", "nästa", "next"]),
    (&["reload", "refresh", "circular arrow", "ladda om", "uppdatera"], &["uppdatera", "läs in igen", "ladda om", "reload", "refresh"]),
    (&["trash", "trash can", "bin", "garbage", "papperskorg", "papperskorgen", "soptunna", "soptunnan", "delete"], &["ta bort", "radera", "delete", "remove"]),
    (&["pencil", "pen", "penna", "pennan", "edit"], &["redigera", "edit", "ändra"]),
    (&["bell", "klocka", "klockan", "notifications"], &["aviseringar", "notiser", "notifications", "notifieringar"]),
    (&["thumbs up", "thumb up", "tumme upp", "tummen upp"], &["gilla", "like"]),
    (
        &["heart", "hjärta", "hjärtat", "like"],
        &["gilla", "like", "favorit", "lägg till i favoriter", "lägg till som favorit", "spara", "spara som favorit", "favorite", "favourite", "add to favorites", "add to favourites", "add to wishlist", "save"],
    ),
    (
        &["star", "stjärna", "stjärnan"],
        &["stjärnmärk", "star", "favorit", "lägg till i favoriter", "lägg till som favorit", "favorite", "favourite", "add to favorites", "add to favourites", "bokmärk", "bookmark"],
    ),
    (&["download", "down arrow with line", "ladda ner", "ladda ned", "nedladdning"], &["ladda ner", "ladda ned", "hämta", "download"]),
    (&["upload", "ladda upp"], &["ladda upp", "upload"]),
    (&["funnel", "tratt", "tratten", "filter"], &["filter", "filtrera", "filters"]),
    (&["calendar", "kalender", "kalendern"], &["kalender", "calendar", "välj datum", "choose date", "pick a date"]),
    (&["speech bubble", "chat bubble", "pratbubbla", "pratbubblan", "comment"], &["kommentera", "kommentar", "kommentarer", "comment", "comments", "chatt", "chat", "meddelanden", "messages"]),
    (&["avatar", "profile picture", "profilbild", "profilbilden", "person", "account"], &["konto", "profil", "min profil", "mitt konto", "account", "profile"]),
    (&["question mark", "frågetecken", "frågetecknet", "help"], &["hjälp", "help"]),
    (&["globe", "jordglob", "jordgloben", "language"], &["språk", "language", "välj språk"]),
    (&["eye", "öga", "ögat"], &["visa lösenord", "show password"]),
    (&["pin", "pushpin", "häftstift", "häftstiftet", "nål", "nålen"], &["fäst", "pin", "fäst överst"]),
    (&["copy", "two squares"], &["kopiera", "copy"]),
    (&["speaker", "högtalare", "högtalaren", "volume", "mute"], &["ljud av", "stäng av ljud", "stäng av ljudet", "volym", "mute", "volume"]),
    (&["full screen", "fullscreen", "helskärm"], &["helskärm", "helskärmsläge", "full screen", "fullscreen"]),
    (&["paper plane", "pappersflygplan", "send"], &["skicka", "send"]),
    (&["paperclip", "paper clip", "gem", "gemet", "attach", "attachment"], &["bifoga", "bifoga fil", "bifoga filer", "attach", "attach files"]),
    (&["play", "triangle", "▶", "spela"], &["spela", "spela upp", "play"]),
    (&["pause", "pausa", "paus", "⏸"], &["pausa", "pause", "paus"]),
    (&["printer", "skrivare", "skrivaren", "print"], &["skriv ut", "print"]),
    (&["house", "hus", "huset", "home"], &["hem", "start", "startsida", "home"]),
    (&["cart", "shopping cart", "basket", "kundvagn", "kundvagnen", "varukorg", "varukorgen"], &["kundvagn", "varukorg", "cart", "basket"]),
    (&["share"], &["dela", "share"]),
    (&["microphone", "mic", "mikrofon", "mikrofonen"], &["mikrofon", "microphone"]),
    (&["minimize", "minimera"], &["minimera", "minimize"]),
    (&["maximize", "maximera"], &["maximera", "maximize"]),
    // The keys of a calculator are called what one says, and not what is written on them.
    (&["0"], &["noll", "zero"]),
    (&["1"], &["ett", "one"]),
    (&["2"], &["två", "two"]),
    (&["3"], &["tre", "three"]),
    (&["4"], &["fyra", "four"]),
    (&["5"], &["fem", "five"]),
    (&["6"], &["sex", "six"]),
    (&["7"], &["sju", "seven"]),
    (&["8"], &["åtta", "eight"]),
    (&["9"], &["nio", "nine"]),
    (&["*"], &["multiplicera med", "multiply by", "multiplicera", "multiply", "gånger", "times"]),
    (&["÷", "/"], &["dividera med", "divide by", "dividera", "divide", "delat med", "delat på"]),
    (&["="], &["lika med", "är lika med", "equals"]),
    (&["%"], &["procent", "percent"]),
    (&[",", "."], &["decimaltecken", "decimalavgränsare", "decimal separator", "decimal point", "komma"]),
    (&["±", "+/-"], &["positivt negativt", "positive negative", "invertera tecken"]),
    (&["√"], &["kvadratrot", "kvadratroten", "square root"]),
    (&["x²"], &["kvadrat", "square"]),
    (&["1/x", "¹/x"], &["reciprok", "reciprocal"]),
    (&["ce"], &["rensa post", "clear entry"]),
    (&["⌫"], &["backsteg", "backspace"]),
];

/// Where something is, which says nothing about what it's called.
const WHERE: [&str; 24] = [
    "a", "at", "en", "ett", "den", "det", "i", "in", "på", "on", "of", "uppe", "nere", "till", "höger", "vänster", "top", "bottom",
    "right", "left", "corner", "hörnet", "symbol", "symbolen",
];

/// What apps call a button that has only a picture on it, when `words` say what the
/// picture is: “Inställningar” for “gear icon”.
pub fn icon_names(words: &str) -> &'static [&'static str] {
    let asked = plain(words);
    let core = without_kind(&asked);
    let telling = |text: &str| -> String {
        let kept: Vec<&str> = text.split_whitespace().filter(|w| !WHERE.contains(w) && !KINDS.contains(w)).collect();
        kept.join(" ")
    };
    // “×” has no letters, and “back arrow” is all there is to say.
    let said = telling(core);
    // “Kugghjulsikonen” and “hjärtikonen”.
    let joined = |seen: &str| said.strip_suffix('s') == Some(seen) || seen.strip_suffix('a') == Some(said.as_str());
    let is = |seen: &&str| *seen == words.trim() || *seen == core || (!said.is_empty() && (*seen == said || joined(seen)));
    ICONS.iter().find(|(seen, _)| seen.iter().any(is)).map_or(&[], |(_, names)| names)
}

/// A word that any name with the same meaning surely has, to look for it in
/// Windows. The longest one, since that says the most.
pub fn telling_word(words: &str) -> Option<String> {
    let asked = plain(words);
    let core = without_kind(&asked);
    words_of(core).into_iter().max_by_key(|w| w.chars().count()).filter(|w| w.chars().count() >= 2).map(str::to_string)
}

/// The words that say the most, when a name may have only some of them. None when there is
/// only one word.
pub fn telling_words(words: &str) -> Vec<String> {
    let asked = plain(words);
    let mut all = words_of(&asked);
    if all.len() < 2 {
        return Vec::new();
    }
    all.retain(|w| w.chars().count() >= 3 || w.chars().all(|c| c.is_ascii_digit()));
    all.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
    all.dedup();
    all.into_iter().take(6).map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_name_in_other_writing_is_the_same() {
        for (words, name) in [
            ("Spara som...", "Spara som…"),
            ("Spara", "Spara\tCtrl+S"),
            ("Spara", "Spara (Ctrl+S)"),
            ("Kopiera", "Kopiera Ctrl+C"),
            ("Kopiera", "Kopiera Skift+F10"),
            ("Uppdatera", "Uppdatera F5"),
            ("Arkiv", "&Arkiv"),
            ("Drag & drop", "Drag && drop"),
            ("Inkorg", "Inkorg (3)"),
            ("129 kr", "129\u{a0}kr"),
            ("Läs mer – nu", "Läs mer - nu"),
            ("Don't save", "Don’t save"),
            ("\"Skicka\"", "Skicka"),
            ("Logga in", "Logga\u{200b} in"),
            ("Skicka-knappen", "Skicka"),
            ("knappen Skicka", "Skicka"),
            ("Skickaknappen", "Skicka"),
            ("Sökrutan", "Sök"),
            ("the Send button", "Send"),
            ("Log-in", "Login"),
            ("E-post:", "Epost"),
            // The picture only has room for the beginning.
            ("Kvartalsrapport för fö…", "Kvartalsrapport för första kvartalet"),
            ("Kvartalsrapport för första kvartalet", "Kvartalsrapport för fö..."),
        ] {
            let unlike = unlike(words, name);
            assert!(unlike.is_some_and(|u| u <= SAME), "{words} / {name}: {unlike:?}");
        }
    }

    #[test]
    fn something_like_it_comes_after_the_same() {
        for (words, name) in [
            ("Hämtade filer", "Hämtade filer – hjälp"),
            ("Inställnigar", "Inställningar"),
            ("Inkorg", "Inkorg 3 olästa"),
            ("Sök", "Sök på YouTube"),
            ("Google Chrome", "Google Chrome - 1 fönster som körs"),
            ("Spara ändringar nu", "Spara ändringar"),
            ("olästa inkorg", "Inkorg, 3 olästa"),
        ] {
            let unlike = unlike(words, name);
            assert!(unlike.is_some_and(|u| u > SAME && u < 1.0), "{words} / {name}: {unlike:?}");
        }
        // Buttons that belong to a row have its name in theirs.
        for (words, name) in [
            ("Fler val för Rapport till styrelsen", "Rapport till styrelsen"),
            ("Rapport till styrelsen – ta bort", "Rapport till styrelsen"),
            ("Rapport till styrelsen", "Fler val för Rapport till styrelsen"),
        ] {
            let unlike = unlike(words, name);
            assert!(unlike.is_none_or(|u| u > ALMOST), "{words} / {name}: {unlike:?}");
        }
    }

    #[test]
    fn another_name_is_something_else() {
        for (words, name) in [
            ("Ja", "Nej"),
            ("OK", "Avbryt"),
            ("Skicka", "Skickat i går av Anna"),
            ("Spara", "Spela"),
            ("Köp", "Kör"),
            ("Ta bort", "Ta emot"),
            ("Stäng", "Sträng"),
            ("", "Skicka"),
            ("Skicka", "…"),
            ("Dela", "Delar av rapporten är klar"),
            ("C++", "C (programspråk)"),
        ] {
            let unlike = unlike(words, name).filter(|u| *u <= 0.3);
            assert_eq!(unlike, None, "{words} / {name}");
        }
    }

    /// A download is called “faktura (2)” when there already is one, and a menu has
    /// “Kopiera länk” right below “Kopiera”.
    #[test]
    fn every_word_and_number_counts_when_there_are_several() {
        for (words, right, wrong) in [
            ("Kopiera länk", "Kopiera länk", "Kopiera"),
            ("Ta bort rad", "Ta bort rad", "Ta bort"),
            ("Stäng flik", "Stäng flik (Ctrl+W)", "Stäng"),
            ("faktura (2)", "faktura (2)", "faktura (1)"),
            ("faktura (2)", "faktura (2).pdf", "faktura (1).pdf"),
            ("faktura", "faktura", "faktura (1)"),
            ("Skärmbild (46).png", "Skärmbild (46).png", "Skärmbild (45).png"),
            ("Årsredovisning 2025", "Årsredovisning 2025", "Årsredovisning 2024"),
            ("Inkorg (3)", "Inkorg", "Inkorg (4)"),
        ] {
            let (right, wrong) = (unlike(words, right).unwrap(), unlike(words, wrong));
            assert!(wrong.is_none_or(|wrong| wrong > right), "{words}: {right} {wrong:?}");
        }
        assert!(unlike("Kopiera länk", "Kopiera länk") == Some(EXACT) && unlike("Kopiera länk", "Kopiera") > Some(EXACT));
        // Another file is something else, but a letter may have come since the picture.
        assert!(unlike("faktura (2)", "faktura (1)").is_some_and(|u| u > SAME && u <= ALMOST));
        assert!(unlike("faktura (2)", "faktura (1).pdf").is_none_or(|u| u > ALMOST));
        assert!(unlike("Årsredovisning 2025", "Årsredovisning 2024").is_none_or(|u| u > ALMOST));
        assert!(unlike("Steg 2", "Steg 2 av 5").is_some_and(|u| u <= ALMOST));
        assert_eq!(whole("Faktura (2)"), "faktura (2)");
        for (words, name, more) in [
            ("Inkorg", "Inkorg (3)", true),
            ("Inkorg", "Inkorg, 3 olästa", true),
            ("Spara", "Spara som…", true),
            ("Spara", "Spara", false),
            ("Kopiera länk", "Kopiera", false),
            ("Spara", "Sparande", false),
        ] {
            assert_eq!(goes_on(words, name), more, "{words} / {name}");
        }
    }

    #[test]
    fn the_word_to_look_for_says_the_most() {
        assert_eq!(telling_word("Hämtade filer").as_deref(), Some("hämtade"));
        assert_eq!(telling_word("knappen Spara som…").as_deref(), Some("spara"));
        assert_eq!(telling_word("OK").as_deref(), Some("ok"));
        assert_eq!(telling_word("×"), None);
        assert_eq!(without_kind("fältet"), "fältet", "there is nothing else");
        assert_eq!(without_kind("c++"), "c++");
    }

    #[test]
    fn a_box_to_tick_is_said_to_be_one() {
        for (words, about) in [
            ("checkbox", Some("")),
            ("Kryssrutan", Some("")),
            ("the checkbox", Some("")),
            ("checkbox Karin Ek", Some("karin ek")),
            ("Karin Ek checkbox", Some("karin ek")),
            ("kryssrutan för Karin Ek", Some("karin ek")),
            ("kryssrutan på raden Karin Ek", Some("karin ek")),
            ("The checkbox next to Karin Ek", Some("karin ek")),
            ("radio button: Standard", Some("standard")),
            ("Karin Ek", None),
            ("Rutan Rubrik", None),
            ("Checkboxar", None),
        ] {
            assert_eq!(about_a_box(words).as_deref(), about, "{words}");
        }
    }

    #[test]
    fn a_box_may_only_say_what_it_is_for() {
        assert!(["", " ", "Markera konversationen", "Välj rad 3", "Select row", "checkbox"].iter().all(|name| says_nothing(name)));
        assert!(!["Visa alla", "Kom ihåg mig", "Checkpoint", "Ta bort"].iter().any(|name| says_nothing(name)));
        assert!(["", " ", "\u{e872}", "\u{f0e8}\u{fe0f}"].iter().all(|name| has_no_words(name)));
        assert!(!["Välj", "+", "−", "…", "›"].iter().any(|name| has_no_words(name)));
    }

    #[test]
    fn an_ai_may_say_what_stands_beside_a_button() {
        for (words, name, rest) in [
            ("Redigera Karin Ek", "Redigera", Some("karin ek")),
            ("Redigera för Karin Ek", "Redigera", Some("karin ek")),
            ("Redigera-knappen för Karin Ek", "Redigera", Some("karin ek")),
            ("Edit button for Karin Ek", "Edit", Some("karin ek")),
            ("Läs mer om Luleå", "Läs mer", Some("luleå")),
            ("Läs mer (Nytt från Luleå)", "Läs mer", Some("nytt från luleå")),
            ("Visa allt under Returer", "Visa allt", Some("returer")),
            ("Returer – Visa allt", "Visa allt", Some("returer")),
            ("papperskorgen Budget 2027", "Budget 2027", Some("papperskorgen")),
            ("Redigera", "Redigera", None),
            ("Redigeras av Karin", "Redigera", None),
            ("Karin Ek", "Redigera", None),
            ("Karin Ek", "", None),
        ] {
            assert_eq!(beside(words, name).as_deref(), rest, "{words} / {name}");
        }
    }

    #[test]
    fn a_button_may_be_called_what_its_row_is() {
        let theirs = |whose: &str, name: &str| named_after(name, "Ta bort", whose);
        assert!(theirs("Karin Ek", "Ta bort Karin Ek").is_some_and(|u| u <= SAME));
        assert!(theirs("Budget", "Ta bort Budget 2027").is_some_and(|u| u > SAME));
        for (whose, name) in [("Budget 2026", "Ta bort Budget 2027"), ("Karin Ek", "Ta bort Karin Ekström"), ("Karin Ek", "Ta bort"), ("", "Ta bort")] {
            assert_eq!(theirs(whose, name), None, "{whose} / {name}");
        }
        assert!(says_all_of("Karin Ek (du)", "Karin Ek") && says_all_of("Om Karin Ek", "karin ek"));
        assert!(!says_all_of("Karin Ekström", "Karin Ek") && !says_all_of("Karin Ek", ""));
    }

    #[test]
    fn a_picture_on_a_button_has_a_usual_name() {
        for (words, name) in [
            ("gear icon", "inställningar"),
            ("Kugghjulet", "settings"),
            ("Kugghjulsikonen", "inställningar"),
            ("hjärtikonen", "gilla"),
            ("sökikonen", "search"),
            ("Stängknappen", "stäng"),
            ("kugghjulet uppe till höger", "inställningar"),
            ("X", "stäng"),
            ("×", "stäng"),
            ("the X button", "close"),
            ("krysset i hörnet", "stäng"),
            ("×", "multiplicera med"),
            ("7", "sju"),
            ("−", "minus"),
            ("+", "lägg till"),
            ("÷", "dividera med"),
            ("=", "lika med"),
            ("three dots", "mer"),
            ("⋮", "more options"),
            ("back arrow", "tillbaka"),
            ("magnifying glass icon", "sök"),
            ("papperskorgen", "ta bort"),
            ("heart icon", "lägg till i favoriter"),
            ("hjärtat", "spara"),
            ("tumme upp", "gilla"),
            ("star icon", "stjärnmärk"),
            ("download icon", "ladda ned"),
            ("question mark in the top right corner", "hjälp"),
            ("profile picture", "konto"),
            ("Mina favoriter", ""),
            ("Ladda ned faktura", ""),
            ("Skicka", ""),
            ("Spara", ""),
            ("back to search results", ""),
            ("Stäng av datorn", ""),
            ("17", ""),
        ] {
            let names = icon_names(words);
            assert_eq!(names.contains(&name), !name.is_empty(), "{words}: {names:?}");
        }
        assert!(!icon_names("krysset").contains(&"multiplicera med"));
        for (seen, names) in ICONS {
            assert!(seen.iter().chain(names.iter()).all(|s| *s == s.to_lowercase()), "{names:?}");
        }
    }

    #[test]
    fn letters_that_differ_are_counted() {
        assert_eq!(distance("spara", "spara", 0), Some(0));
        assert_eq!(distance("spara", "sparr", 1), Some(1));
        assert_eq!(distance("spara", "skapa", 1), None);
        assert_eq!(distance("", "ab", 2), Some(2));
        assert_eq!(distance("ab", "abcd", 1), None);
    }
}
