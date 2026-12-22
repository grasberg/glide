// Part 5: Command normalization, shortcut parsing (English & Swedish),
// spoken stop detection, and local command parsing.
use regex::Regex;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

struct CommandRegexes {
    prefix_glide: Regex,
    prefix_en_polite: Regex,
    prefix_sv_polite: Regex,
    prefix_please: Regex,
    suffix_please: Regex,
    chord_only: Regex,
    open_cmd: Regex,
    sv_scroll: Regex,
    en_scroll: Regex,
    en_screen: Regex,
    sv_screen: Regex,
    record_cmd: Regex,
    rel_tab: Regex,
    num_tab: Regex,
    arrow_key: Regex,
}

fn cmd_regexes() -> &'static CommandRegexes {
    static RE: OnceLock<CommandRegexes> = OnceLock::new();
    RE.get_or_init(|| CommandRegexes {
        prefix_glide: Regex::new(r"(?i)^(?:(?:hey|hej),?\s+)?glide,?\s+").unwrap(),
        prefix_en_polite: Regex::new(r"(?i)^(?:please,?\s+)?(?:can|could)\s+you\s+").unwrap(),
        prefix_sv_polite: Regex::new(r"(?i)^(?:snälla,?\s+)?(?:kan|skulle)\s+du(?:\s+kunna)?\s+")
            .unwrap(),
        prefix_please: Regex::new(r"(?i)^(?:please|snälla),?\s+").unwrap(),
        suffix_please: Regex::new(r",? (?:please|tack|snälla)$").unwrap(),
        chord_only: Regex::new(
            r"(?i)^(?:(?:primary|ctrl|alt|shift|meta)\s*\+\s*){0,4}(?:[a-z0-9,./=\[\]-]|space|enter|tab|escape|backspace|delete|home|end|left|right|up|down|pageup|pagedown)$",
        )
        .unwrap(),
        open_cmd: Regex::new(
            r"^(?:open (?:up )?(?:(?:my|the) )?|öppna (?:upp )?(?:(?:min|mitt|mina) )?)([a-z0-9åäö\-+_. ]+?)(?: (app|folder|appen|mappen))?$",
        )
        .unwrap(),
        sv_scroll: Regex::new(
            r"^(?:skrolla|rulla) (upp|ner|uppåt|nedåt)(?: (lite(?: till| mer)?|mer|igen|\d+))?$",
        )
        .unwrap(),
        en_scroll: Regex::new(
            r"^scroll (up|down)(?: (a (?:little(?: bit)?|bit)(?: more)?|more|again|\d+))?$",
        )
        .unwrap(),
        en_screen: Regex::new(
            r"^(?:(?:switch to|go to|show|use) )?(?:the )?(?:screen (\d+)|(main|first|primary|second|other|third|fourth) screen)$",
        )
        .unwrap(),
        sv_screen: Regex::new(
            r"^(?:(?:byt till|gå till|visa|använd|välj) )?(?:skärm (\d+|ett|två|tre|fyra)|(huvudskärmen|första skärmen|andra skärmen|tredje skärmen|fjärde skärmen))$",
        )
        .unwrap(),
        record_cmd: Regex::new(r"^(?:record|spela in) (\d+)(?: seconds?| sekunder)?$").unwrap(),
        rel_tab: Regex::new(r"^(?:go|switch) to (?:the )?((?:next|previous|last) tab)$").unwrap(),
        num_tab: Regex::new(r"^(?:go to |switch to )?tab ([1-9])$").unwrap(),
        arrow_key: Regex::new(r"^press (?:the )?(left|right|up|down) arrow(?: key)?$").unwrap(),
    })
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    out
}

fn alias_key(part: &str) -> &str {
    match part {
        "control" | "ctl" => "ctrl",
        "cmd" | "command" => "primary",
        "win" | "windows" | "super" | "os" | "gui" => "meta",
        "option" | "opt" => "alt",
        "return" | "cr" => "enter",
        "esc" => "escape",
        "del" => "delete",
        "bs" => "backspace",
        "spacebar" | "space bar" => "space",
        "arrowup" | "arrow_up" | "arrow up" => "up",
        "arrowdown" | "arrow_down" | "arrow down" => "down",
        "arrowleft" | "arrow_left" | "arrow left" => "left",
        "arrowright" | "arrow_right" | "arrow right" => "right",
        "pgup" | "page_up" | "page up" | "prior" => "pageup",
        "pgdn" | "page_down" | "page down" | "next" => "pagedown",
        "equal" | "equals" => "=",
        "minus" | "dash" | "hyphen" => "-",
        "comma" => ",",
        "period" | "dot" => ".",
        "slash" | "forwardslash" => "/",
        "bracketleft" | "leftbracket" => "[",
        "bracketright" | "rightbracket" => "]",
        other => other,
    }
}

pub fn normalize_shortcut(value: &str) -> String {
    let lowered = value.to_lowercase();
    let collapsed = collapse_ws(&lowered);
    let trimmed = collapsed.trim();
    let mut out = String::with_capacity(trimmed.len());
    for (i, raw_part) in trimmed.split('+').enumerate() {
        if i > 0 {
            out.push('+');
        }
        let part = raw_part.trim();
        out.push_str(alias_key(part));
    }
    out
}

pub fn without_command_prefix(input: &str) -> String {
    // Fast skip: if input starts with a letter that cannot begin any command prefix,
    // skip all four regex replacements immediately.
    let first = input.as_bytes().first().copied().unwrap_or(0).to_ascii_lowercase();
    if !matches!(first, b'h' | b'g' | b'p' | b'c' | b's' | b'k') {
        return input.to_owned();
    }
    let re = cmd_regexes();
    let s1 = if first == b'h' || first == b'g' {
        re.prefix_glide.replace(input, "")
    } else {
        std::borrow::Cow::Borrowed(input)
    };
    let f2 = s1.as_bytes().first().copied().unwrap_or(0).to_ascii_lowercase();
    let s2 = if matches!(f2, b'p' | b'c') {
        re.prefix_en_polite.replace(&s1, "")
    } else {
        s1
    };
    let f3 = s2.as_bytes().first().copied().unwrap_or(0).to_ascii_lowercase();
    let s3 = if matches!(f3, b's' | b'k') {
        re.prefix_sv_polite.replace(&s2, "")
    } else {
        s2
    };
    let f4 = s3.as_bytes().first().copied().unwrap_or(0).to_ascii_lowercase();
    if matches!(f4, b'p' | b's') {
        re.prefix_please.replace(&s3, "").into_owned()
    } else {
        s3.into_owned()
    }
}

fn without_trailing_punct(s: &str) -> &str {
    s.trim_end_matches(['.', '!', '?'])
}

pub fn spoken(input: &str) -> String {
    let lowered = input.trim().to_lowercase();
    let no_punct = without_trailing_punct(&lowered).trim();
    let collapsed = collapse_ws(no_punct);
    let stripped = without_command_prefix(&collapsed);
    if stripped.ends_with("please") || stripped.ends_with("tack") || stripped.ends_with("snälla") {
        cmd_regexes()
            .suffix_please
            .replace(&stripped, "")
            .into_owned()
    } else {
        stripped
    }
}

pub fn spoken_stop(text: &str) -> bool {
    let nfc: String = text.nfc().collect();
    let lower = nfc.to_lowercase();
    let collapsed = collapse_ws(&lower);
    let trimmed = without_trailing_punct(collapsed.trim_end()).trim();
    matches!(
        trimmed,
        "stop" | "stop listening" | "stopp" | "sluta" | "sluta lyssna" | "avbryt"
    )
}

fn map_app_name(text: &str) -> String {
    let lowered = text.trim().to_lowercase();
    let collapsed = collapse_ws(&lowered);
    let stripped = collapsed.strip_suffix(".app").unwrap_or(&collapsed);
    match stripped {
        "safari" | "web browser" | "default browser" | "webbläsaren" | "webbläsare" => {
            "browser".into()
        }
        "google chrome" => "chrome".into(),
        "microsoft edge" => "edge".into(),
        "microsoft word" => "word".into(),
        "microsoft excel" => "excel".into(),
        "microsoft teams" => "teams".into(),
        "visual studio code" | "vs code" => "vscode".into(),
        "finder" | "file explorer" | "utforskaren" | "utforskare" | "filer" | "filutforskaren" => {
            "files".into()
        }
        "system settings" | "system preferences" | "inställningar" | "inställningarna" => {
            "settings".into()
        }
        "photo booth" | "kamera" | "kameran" => "camera".into(),
        "apple music" | "musik" => "music".into(),
        "miniräknaren" | "miniräknare" | "kalkylatorn" | "kalkylator" => "calculator".into(),
        "anteckningar" | "anteckningsblock" => "notepad".into(),
        "kalender" | "kalendern" => "calendar".into(),
        "mejl" | "epost" | "e-post" => "mail".into(),
        "skrivbordet" | "skrivbord" => "desktop".into(),
        "hämtade filer" | "nedladdningar" => "downloads".into(),
        "dokument" => "documents".into(),
        "bilder" => "pictures".into(),
        "videor" | "filmer" => "videos".into(),
        "terminalen" => "terminal".into(),
        other => other.into(),
    }
}

pub fn map_app_name_pub(text: &str) -> String {
    map_app_name(text)
}

/// Long names that speech-to-text often gets a letter or two wrong in.
const OFTEN_MISHEARD: [&str; 7] = [
    "anteckningar", "anteckningsblock", "utforskaren", "inställningar", "miniräknaren",
    "kalkylatorn", "nedladdningar",
];

/// The name someone meant, when a long one was heard almost right, such as
/// “antekningar”. Short names are too alike to guess.
pub fn heard_app(name: &str) -> String {
    let lower = collapse_ws(&name.trim().to_lowercase());
    let near = |known: &&&str| {
        lower.chars().count() >= 10
            && crate::app_index::bounded_edit_distance(&lower, known, 2).is_some()
    };
    match OFTEN_MISHEARD.iter().find(near) {
        Some(known) => map_app_name(known),
        None => name.trim().to_string(),
    }
}

pub fn is_known_app(name: &str) -> bool {
    is_folder(name) || is_program_or_win_app(name)
}

/// True when `name` is a clean application display name that can be resolved safely
/// against installed Windows Start Menu shortcuts or App Paths (no paths, URLs, or shells).
pub fn is_safe_app_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 80 {
        return false;
    }
    let lower = trimmed.to_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    if matches!(
        stem,
        "cmd"
            | "powershell"
            | "pwsh"
            | "wscript"
            | "cscript"
            | "mshta"
            | "rundll32"
            | "regsvr32"
            | "certutil"
            | "bitsadmin"
            | "bash"
            | "sh"
            | "wsl"
            | "regedit"
            | "reg"
            | "schtasks"
            | "net"
            | "net1"
            | "sc"
            | "diskpart"
            | "format"
    ) {
        return false;
    }
    // Reject paths, schemes, shell metacharacters, and control characters
    trimmed.chars().all(|c| {
        c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '+')
    })
}

/// Permissive app/target name check used ONLY when the user explicitly enabled
/// `allow_all` in Settings on their own PC. Allows shells (`cmd`, `powershell`,
/// `pwsh`, `wt`), system tools, and paths/URLs while still rejecting control chars.
pub fn is_valid_unrestricted_app_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 260
        && !trimmed.chars().any(|c| c.is_control())
}

pub fn is_chord_only(s: &str) -> bool {
    cmd_regexes().chord_only.is_match(s)
}

fn is_folder(name: &str) -> bool {
    matches!(name, "desktop" | "downloads" | "documents" | "pictures" | "videos")
}

fn is_program_or_win_app(name: &str) -> bool {
    matches!(
        name,
        "calendar"
            | "mail"
            | "calculator"
            | "notes"
            | "files"
            | "browser"
            | "settings"
            | "music"
            | "camera"
            | "spotify"
            | "slack"
            | "textedit"
            | "notepad"
            | "chrome"
            | "edge"
            | "word"
            | "excel"
            | "vscode"
            | "whatsapp"
            | "teams"
            | "firefox"
            | "brave"
            | "terminal"
    )
}

pub enum StepOut {
    Press(String),
    Scroll(i32),
    Type(String),
    Label(String),
    Open(String),
    Click,
    RightClick,
    DoubleClick,
    CopyFullScreen,
    SwitchScreenNext,
    SwitchScreenNum(i32),
    Record(i32),
}

pub fn shortcut_lookup(text: &str, swedish: bool) -> Option<StepOut> {
    let nav = match text {
        "go back" => Some("alt+left"),
        "go forward" => Some("alt+right"),
        "switch apps" => Some("alt+tab"),
        "scroll to the top" => Some("ctrl+home"),
        "scroll to the bottom" => Some("ctrl+end"),
        "start of line" => Some("home"),
        "end of line" => Some("end"),
        "select to the start of the line" => Some("shift+home"),
        "select to the end of the line" => Some("shift+end"),
        "select previous word" => Some("ctrl+shift+left"),
        "select next word" => Some("ctrl+shift+right"),
        _ => None,
    };
    if let Some(k) = nav {
        return Some(StepOut::Press(k.into()));
    }
    let en_key = match text {
        "new tab" | "open a new tab" | "open new tab" => Some("primary+t"),
        "next tab" => Some("ctrl+tab"),
        "previous tab" => Some("ctrl+shift+tab"),
        "last tab" => Some("primary+9"),
        "reopen closed tab" | "reopen the last tab" => Some("primary+shift+t"),
        "address bar" | "select the address bar" | "focus the address bar" => Some("primary+l"),
        "find on page" | "find on this page" => Some("primary+f"),
        "zoom in" => Some("primary+="),
        "zoom out" => Some("primary+-"),
        "reset zoom" | "actual size" => Some("primary+0"),
        "page down" => Some("pagedown"),
        "page up" => Some("pageup"),
        "select all" => Some("primary+a"),
        "copy selection" | "copy the selection" | "copy selected text" => Some("primary+c"),
        "bold the selection" | "bold selected text" => Some("primary+b"),
        "italicize the selection" | "italicize selected text" => Some("primary+i"),
        "underline the selection" | "underline selected text" => Some("primary+u"),
        _ => None,
    };
    if let Some(k) = en_key {
        return Some(StepOut::Press(k.into()));
    }
    let re = cmd_regexes();
    if swedish {
        let sv_nav = match text {
            "gå tillbaka" | "bakåt" => Some("alt+left"),
            "gå framåt" | "framåt" => Some("alt+right"),
            "byt fönster" | "byt app" => Some("alt+tab"),
            "skrolla längst upp" => Some("ctrl+home"),
            "skrolla längst ner" => Some("ctrl+end"),
            _ => None,
        };
        if let Some(k) = sv_nav {
            return Some(StepOut::Press(k.into()));
        }
        let sv_key = match text {
            "ny flik" | "öppna ny flik" | "öppna en ny flik" => Some("primary+t"),
            "nästa flik" => Some("ctrl+tab"),
            "föregående flik" => Some("ctrl+shift+tab"),
            "stäng flik" | "stäng fliken" => Some("primary+w"),
            "öppna stängd flik" => Some("primary+shift+t"),
            "adressfältet" => Some("primary+l"),
            "sök på sidan" => Some("primary+f"),
            "ladda om" | "uppdatera sidan" => Some("primary+r"),
            "zooma in" => Some("primary+="),
            "zooma ut" => Some("primary+-"),
            "återställ zoom" => Some("primary+0"),
            "markera allt" => Some("primary+a"),
            "kopiera" => Some("primary+c"),
            "klistra in" => Some("primary+v"),
            "klipp ut" => Some("primary+x"),
            "ångra" => Some("primary+z"),
            "gör om" => Some("primary+y"),
            "spara" => Some("primary+s"),
            "sidan ner" => Some("pagedown"),
            "sidan upp" => Some("pageup"),
            _ => None,
        };
        if let Some(k) = sv_key {
            return Some(StepOut::Press(k.into()));
        }
        if text.starts_with("skrolla ") || text.starts_with("rulla ") {
            if let Some(cap) = re.sv_scroll.captures(text) {
                let dir = cap.get(1).unwrap().as_str();
                let amount = cap.get(2).map(|m| m.as_str());
                let up = dir == "upp" || dir == "uppåt";
                let dy: i32 = match amount {
                    Some(a) if a.starts_with("lite") => 200,
                    None | Some("mer") | Some("igen") => 600,
                    Some(n) => n.parse::<i32>().unwrap_or(600),
                };
                return Some(StepOut::Scroll(if up { -dy } else { dy }));
            }
        }
        if text == "högerklicka" || text == "höger klicka" {
            return Some(StepOut::RightClick);
        }
        if text == "dubbelklicka" || text == "dubbel klicka" {
            return Some(StepOut::DoubleClick);
        }
        if matches!(text, "skärmdump" | "ta skärmdump" | "ta en skärmdump") {
            return Some(StepOut::CopyFullScreen);
        }
    }
    if text.starts_with("go ") || text.starts_with("switch ") || text.starts_with("tab ") {
        if let Some(cap) = re.rel_tab.captures(text) {
            let k = match cap.get(1).unwrap().as_str() {
                "next tab" => "ctrl+tab",
                "previous tab" => "ctrl+shift+tab",
                "last tab" => "primary+9",
                _ => return None,
            };
            return Some(StepOut::Press(k.into()));
        }
        if let Some(cap) = re.num_tab.captures(text) {
            return Some(StepOut::Press(format!("primary+{}", &cap[1])));
        }
    }
    if text.starts_with("press ") {
        if let Some(cap) = re.arrow_key.captures(text) {
            return Some(StepOut::Press(cap[1].into()));
        }
    }
    if text.starts_with("scroll ") {
        if let Some(cap) = re.en_scroll.captures(text) {
            let dir = &cap[1];
            let amount = cap.get(2).map(|m| m.as_str());
            let dy: i32 = match amount {
                Some(a) if a.starts_with("a ") => 200,
                None | Some("more") | Some("again") => 600,
                Some(n) => n.parse::<i32>().unwrap_or(600),
            };
            return Some(StepOut::Scroll(if dir == "up" { -dy } else { dy }));
        }
    }
    if matches!(text, "right-click" | "right click") {
        return Some(StepOut::RightClick);
    }
    if matches!(text, "double-click" | "double click") {
        return Some(StepOut::DoubleClick);
    }
    if matches!(
        text,
        "screenshot" | "take a screenshot" | "copy a screenshot"
    ) {
        return Some(StepOut::CopyFullScreen);
    }
    None
}

fn quick_command(input: &str, language: &str) -> Option<StepOut> {
    let nfc: String = input.nfc().collect();
    let lower = nfc.to_lowercase().replace('’', "'");
    let collapsed = collapse_ws(&lower);
    let key = without_trailing_punct(collapsed.trim_end()).trim();
    let lang = match language {
        "en" | "sv" => language,
        _ => "auto",
    };
    let (cmd, is_en) = match key {
        "scroll down" => ("down", true),
        "scroll up" => ("up", true),
        "open calculator" => ("calculator", true),
        "open browser" => ("browser", true),
        "rulla nedåt" | "skrolla ner" => ("down", false),
        "rulla uppåt" | "skrolla upp" => ("up", false),
        "öppna miniräknaren" => ("calculator", false),
        "öppna webbläsaren" => ("browser", false),
        _ => return None,
    };
    if lang != "auto" && !is_en && lang != "sv" {
        return None;
    }
    match cmd {
        "up" => Some(StepOut::Scroll(-600)),
        "down" => Some(StepOut::Scroll(600)),
        other => Some(StepOut::Open(other.into())),
    }
}

pub fn parse_local(input: &str, language: &str) -> Option<StepOut> {
    parse_local_with_options(input, language, false)
}

pub fn parse_local_with_options(input: &str, language: &str, allow_all: bool) -> Option<StepOut> {
    let swedish = language == "auto" || language == "sv";
    let trimmed_start = input.trim_start();
    if trimmed_start
        .as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"type "))
    {
        let rest = &trimmed_start[5..];
        if !rest.trim().is_empty() {
            return Some(StepOut::Type(rest.into()));
        }
    }
    if swedish
        && trimmed_start
            .as_bytes()
            .get(..6)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"skriv "))
    {
        let rest = &trimmed_start[6..];
        if !rest.trim().is_empty() {
            return Some(StepOut::Type(rest.into()));
        }
    }
    let trimmed = input.trim();
    if trimmed
        .as_bytes()
        .get(..6)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"label "))
    {
        return Some(StepOut::Label(trimmed[6..].into()));
    }

    let text = spoken(input);
    let re = cmd_regexes();
    // “Open a new tab” is a shortcut, not an app.
    if let Some(step) = shortcut_lookup(&text, swedish) {
        return Some(step);
    }
    if text.starts_with("open ") || (swedish && text.starts_with("öppna ")) {
        if let Some(cap) = re.open_cmd.captures(&text) {
            let m0 = cap.get(0).unwrap().as_str();
            if m0.starts_with("open ") || swedish {
                let name = map_app_name(&cap[1]);
                let kind = cap.get(2).map(|m| m.as_str()).unwrap_or("");
                let is_app = kind == "app" || kind == "appen";
                let is_fld = kind == "folder" || kind == "mappen";
                let app_allowed = is_program_or_win_app(&name)
                    || is_safe_app_name(&name)
                    || (allow_all && is_valid_unrestricted_app_name(&name));
                // “Open Chrome and look for…” is a longer request, not one app.
                let one_app = !name.split(' ').any(begins_next_part)
                    || crate::app_index::is_installed(&name);
                if one_app && ((!is_app && is_folder(&name)) || (!is_fld && app_allowed)) {
                    return Some(StepOut::Open(name));
                }
            }
        }
    }

    // press ... (skip allocating spaced/stripped if input does not contain "press")
    if text.contains("press ") || trimmed.len() >= 6 && trimmed.to_ascii_lowercase().contains("press ") {
        let spaced = collapse_ws(trimmed);
        let stripped_spaced = without_command_prefix(&spaced);
        for candidate in [trimmed, stripped_spaced.as_str(), text.as_str()] {
            if candidate
                .as_bytes()
                .get(..6)
                .is_some_and(|b| b.eq_ignore_ascii_case(b"press "))
            {
                let rest = &candidate[6..];
                if rest.is_empty() {
                    continue;
                }
                let mut press = normalize_shortcut(rest);
                if !press.contains('+') && press.contains(' ') {
                    let mut words: Vec<&str> = press.split(' ').collect();
                    let mut mods: Vec<String> = Vec::new();
                    while mods.len() < 4 && words.len() > 1 {
                        let k = normalize_shortcut(words[0]);
                        if !matches!(k.as_str(), "primary" | "ctrl" | "alt" | "shift" | "meta") {
                            break;
                        }
                        mods.push(k);
                        words.remove(0);
                    }
                    let tail = normalize_shortcut(&words.join(" "));
                    if mods.is_empty() {
                        press = tail;
                    } else {
                        mods.push(tail);
                        press = mods.join("+");
                    }
                }
                if re.chord_only.is_match(&press) {
                    return Some(StepOut::Press(press));
                }
            }
        }
    }

    if text == "click" || (swedish && text == "klicka") {
        return Some(StepOut::Click);
    }

    if matches!(text.as_str(), "switch screen" | "next screen")
        || (swedish && matches!(text.as_str(), "byt skärm" | "nästa skärm" | "växla skärm"))
    {
        return Some(StepOut::SwitchScreenNext);
    }

    if text.contains("screen") {
        if let Some(cap) = re.en_screen.captures(&text) {
            if cap.get(2).map(|m| m.as_str()) == Some("other") {
                return Some(StepOut::SwitchScreenNext);
            }
            let num = if let Some(d) = cap.get(1) {
                d.as_str().parse::<i32>().unwrap_or(0)
            } else {
                match cap.get(2).map(|m| m.as_str()) {
                    Some("main" | "first" | "primary") => 1,
                    Some("second") => 2,
                    Some("third") => 3,
                    Some("fourth") => 4,
                    _ => 0,
                }
            };
            if (1..=8).contains(&num) {
                return Some(StepOut::SwitchScreenNum(num));
            }
        }
    }

    if swedish && text.contains("skärm") {
        if let Some(cap) = re.sv_screen.captures(&text) {
            let raw = cap
                .get(1)
                .or_else(|| cap.get(2))
                .map(|m| m.as_str())
                .unwrap_or("");
            let num = if raw.bytes().all(|b| b.is_ascii_digit()) && !raw.is_empty() {
                raw.parse::<i32>().unwrap_or(0)
            } else {
                match raw {
                    "ett" | "huvudskärmen" | "första skärmen" => 1,
                    "två" | "andra skärmen" => 2,
                    "tre" | "tredje skärmen" => 3,
                    "fyra" | "fjärde skärmen" => 4,
                    _ => 0,
                }
            };
            if (1..=8).contains(&num) {
                return Some(StepOut::SwitchScreenNum(num));
            }
        }
    }

    if text.starts_with("record ") || (swedish && text.starts_with("spela in ")) {
        if let Some(cap) = re.record_cmd.captures(&text) {
            if text.starts_with("record ") || swedish {
                if let Ok(sec) = cap[1].parse::<i32>() {
                    return Some(StepOut::Record(sec));
                }
            }
        }
    }

    quick_command(input, language)
}

/// Words between two things to do in one sentence.
fn begins_next_part(word: &str) -> bool {
    matches!(word, "and" | "then" | "och" | "sedan" | "sen" | "därefter")
}

/// The first thing to do in a sentence that goes on after it, such as “open
/// Chrome” in “open Chrome and look for…”. Only a built-in command that never
/// needs a question, and only when what follows shows that it's complete.
pub fn first_part(text: &str, language: &str, allow_all: bool) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let plain = |word: &str| {
        word.trim_matches(|c: char| c.is_ascii_punctuation()).to_lowercase()
    };
    for (i, word) in words.iter().enumerate().skip(1) {
        let ends_before = words[i - 1].ends_with([',', '.', ';']);
        if !ends_before && !begins_next_part(&plain(word)) {
            continue;
        }
        let part = words[..i].join(" ");
        let part = part.trim_end_matches([',', '.', ';']);
        // “Hey Glide,” is no command, so the next pause is tried too.
        let Some(step) = parse_local_with_options(part, language, allow_all) else {
            continue;
        };
        let keys = match &step {
            StepOut::Press(keys) => Some(keys.as_str()),
            _ => None,
        };
        let action = match step {
            StepOut::Open(_) => "open",
            StepOut::Scroll(_) => "scroll",
            StepOut::SwitchScreenNext | StepOut::SwitchScreenNum(_) => "switch_screen",
            StepOut::Press(_) => "press",
            // Whatever comes later in the sentence comes after this one.
            _ => return None,
        };
        let says_no = words[..i]
            .iter()
            .any(|w| matches!(plain(w).as_str(), "inte" | "aldrig" | "not" | "never"));
        let harmless = !says_no && !crate::controls::needs_review(action, keys);
        return harmless.then(|| part.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str) -> String {
        match parse_local(text, "sv") {
            Some(StepOut::Open(app)) => format!("open {app}"),
            Some(StepOut::Press(keys)) => format!("press {keys}"),
            Some(StepOut::Scroll(dy)) => format!("scroll {dy}"),
            Some(_) => "other".into(),
            None => "ask the AI".into(),
        }
    }

    #[test]
    fn a_longer_request_is_not_the_name_of_an_app() {
        assert_eq!(shown("öppna chrome"), "open chrome");
        assert_eq!(shown("öppna chrome och sök efter väder"), "ask the AI");
        assert_eq!(shown("open notepad and then scroll down"), "ask the AI");
    }

    #[test]
    fn a_long_name_heard_almost_right_is_put_right() {
        for heard in ["antekningar", "Anteknningar", "antäckningar", "Anteckningar"] {
            assert_eq!(heard_app(heard), "notepad", "{heard}");
        }
        for other in ["Chrome", "kronor", "notepaf", "Visual Studio Code", "antagningar"] {
            assert_eq!(heard_app(other), other);
        }
    }

    #[test]
    fn opening_a_tab_is_not_opening_an_app() {
        assert_eq!(shown("öppna en ny flik"), "press primary+t");
        assert_eq!(shown("open a new tab"), "press primary+t");
        assert_eq!(shown("öppna stängd flik"), "press primary+shift+t");
    }

    #[test]
    fn the_first_part_is_known_before_the_sentence_ends() {
        let first = |text: &str| first_part(text, "auto", false);
        for (said, part) in [
            ("Öppna Chrome och", "Öppna Chrome"),
            ("Öppna Chrome och sök efter väd", "Öppna Chrome"),
            ("Hej Glide, öppna anteckningar, och skriv", "Hej Glide, öppna anteckningar"),
            ("Open notepad. Then write", "Open notepad"),
            ("Skrolla ner och klicka på", "Skrolla ner"),
            ("Byt skärm och sen", "Byt skärm"),
            ("Öppna en ny flik och gå till", "Öppna en ny flik"),
        ] {
            assert_eq!(first(said).as_deref(), Some(part), "{said}");
        }
        for wait in [
            // Nothing after it shows that it's complete.
            "Öppna Chrome",
            "Öppna Chro",
            // These can need a question, or write what someone says.
            "Tryck enter och öppna Chrome",
            "press enter and open Chrome",
            "Skriv hej och öppna Chrome",
            "klicka och öppna Chrome",
            "Stäng fliken och öppna Chrome",
            // Not a command to begin with.
            "Berätta hur man öppnar Chrome och",
            "Om du ser ett fel, öppna Chrome och",
            "Öppna inte Chrome och",
            "",
        ] {
            assert_eq!(first(wait), None, "{wait}");
        }
        assert_eq!(first_part("Öppna powershell och", "sv", false), None);
    }
}
