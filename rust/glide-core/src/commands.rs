// Part 5: Command normalization, shortcut parsing (English & Swedish),
// spoken stop detection, and local command parsing.
use crate::lang::t;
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
            r"(?i)^(?:meta|(?:(?:primary|ctrl|alt|shift|meta)\s*\+\s*){0,4}(?:[a-z0-9,./=\[\]-]|plus|f[1-9]|f1[0-2]|space|enter|tab|escape|backspace|delete|home|end|left|right|up|down|pageup|pagedown))$",
        )
        .unwrap(),
        open_cmd: Regex::new(
            r"^(?:(?:open|start|launch) (?:up )?(?:(?:my|the) )?|(?:öppna|starta) (?:upp )?(?:(?:min|mitt|mina) )?)([a-z0-9åäö\-+_. ]+?)(?: (app|folder|appen|mappen))?$",
        )
        .unwrap(),
        sv_scroll: Regex::new(
            r"^(?:skrolla|scrolla|rulla) (?:längre )?(upp|ner|ned|uppåt|nedåt|neråt|ner åt)(?: (lite(?: till| mer)?|mer|igen|\d+))?$",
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
        "pgdn" | "page_down" | "page down" => "pagedown",
        "equal" | "equals" => "=",
        "minus" | "dash" | "hyphen" => "-",
        "comma" => ",",
        "period" | "dot" => ".",
        "slash" | "forwardslash" => "/",
        "bracketleft" | "leftbracket" => "[",
        "bracketright" | "rightbracket" => "]",
        other => sound_key(other).unwrap_or(other),
    }
}

/// The keys for sound and for what plays: their code in Windows, and what they are called.
/// Windows takes them itself, whatever is in front.
pub const FOR_SOUND: [(&str, i32, &str, &str); 7] = [
    ("mute", 173, "Mute", "Ljud av"),
    ("volumedown", 174, "Volume Down", "Volym ned"),
    ("volumeup", 175, "Volume Up", "Volym upp"),
    ("nexttrack", 176, "Next Track", "Nästa låt"),
    ("prevtrack", 177, "Previous Track", "Förra låten"),
    ("mediastop", 178, "Stop Playing", "Stoppa det som spelas"),
    ("playpause", 179, "Play/Pause", "Spela/Pausa"),
];

pub fn is_for_sound(keys: &str) -> bool {
    FOR_SOUND.iter().any(|(key, ..)| *key == keys)
}

/// An AI has many names for them: `Volume Up`, `volume_up` and `AudioVolumeUp`. Not `next` or
/// `play`, which are words on buttons.
fn sound_key(part: &str) -> Option<&'static str> {
    // “Volume down 20%” asks for more than one press.
    if part.contains(|c: char| !c.is_ascii_alphabetic() && !matches!(c, ' ' | '_' | '-' | '/')) {
        return None;
    }
    let bare: String = part.chars().filter(char::is_ascii_alphabetic).collect();
    Some(match bare.as_str() {
        "mute" | "unmute" | "volumemute" | "volmute" | "audiovolumemute" => "mute",
        "volumedown" | "voldown" | "audiovolumedown" => "volumedown",
        "volumeup" | "volup" | "audiovolumeup" => "volumeup",
        "nexttrack" | "medianext" | "medianexttrack" | "mediatracknext" => "nexttrack",
        "prevtrack" | "previoustrack" | "mediaprev" | "mediaprevious" | "mediaprevtrack" | "mediaprevioustrack" | "mediatrackprevious" => "prevtrack",
        "mediastop" => "mediastop",
        "playpause" | "mediaplaypause" | "mediaplay" | "mediapause" => "playpause",
        _ => return None,
    })
}

pub fn normalize_shortcut(value: &str) -> String {
    let lowered = value.to_lowercase();
    let collapsed = collapse_ws(&lowered);
    let trimmed = collapsed.trim();
    // Plus is a key of its own, too: “ctrl++” makes things larger.
    let plus = trimmed.strip_suffix('+').filter(|rest| rest.is_empty() || rest.trim_end().ends_with('+'));
    let keys = plus.map_or_else(|| trimmed.to_string(), |rest| format!("{rest}plus"));
    let mut mods: Vec<(u8, &str)> = Vec::new();
    let mut non_mods: Vec<&str> = Vec::new();
    for raw_part in keys.split('+') {
        let part = alias_key(raw_part.trim());
        let rank = match part {
            "primary" | "ctrl" => Some(0u8),
            "alt" => Some(1),
            "shift" => Some(2),
            "meta" => Some(3),
            _ => None,
        };
        if let Some(r) = rank {
            if !mods.iter().any(|(existing, _)| *existing == r) {
                mods.push((r, part));
            }
        } else {
            // Preserve empty segments (e.g. malformed "ctrl++s") so validation still rejects them.
            non_mods.push(part);
        }
    }
    // Single modifier key like "meta" stays untouched; otherwise sort modifiers canonically.
    if non_mods.is_empty() && !mods.is_empty() {
        mods.sort_by_key(|(r, _)| *r);
        return mods.into_iter().map(|(_, p)| p).collect::<Vec<_>>().join("+");
    }
    mods.sort_by_key(|(r, _)| *r);
    let mut out = Vec::with_capacity(mods.len() + non_mods.len());
    out.extend(mods.into_iter().map(|(_, p)| p));
    out.extend(non_mods);
    out.join("+")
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
    let lowered = input.trim().nfc().collect::<String>().to_lowercase();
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

/// Someone says stop, in their own way: “stopp”, “nej, stopp stopp!” or “Glide,
/// sluta nu”. With any other word in it, it's a request: “stoppa musiken”.
pub fn spoken_stop(text: &str) -> bool {
    let lower = text.nfc().collect::<String>().to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let stops = |w: &str| matches!(w, "stop" | "stopp" | "stoppa" | "stanna" | "sluta" | "avbryt" | "cancel");
    let small = |w: &str| {
        matches!(
            w,
            "nej" | "no" | "hey" | "hej" | "glide" | "nu" | "now" | "genast" | "direkt" | "snälla" | "please" | "tack" | "lyssna" | "listening"
        )
    };
    words.iter().any(|w| stops(w)) && words.iter().all(|w| stops(w) || small(w))
}

/// “Sluta lyssna”: a stop that is about the microphone too, and not only about what is being done.
/// “Stopp, lyssna!” asks for the opposite.
pub fn stops_listening(text: &str) -> bool {
    let lower = text.nfc().collect::<String>().to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    spoken_stop(text) && words.windows(2).any(|pair| matches!(pair, ["sluta", "lyssna"] | ["stop", "listening"]))
}

/// Glide's own name for something that people call many things, in either language.
fn usual_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "safari" | "web browser" | "default browser" | "webbläsaren" | "webbläsare" => "browser",
        "google chrome" => "chrome",
        "microsoft edge" => "edge",
        "microsoft word" => "word",
        "microsoft excel" => "excel",
        "microsoft teams" => "teams",
        "visual studio code" | "vs code" => "vscode",
        "finder" | "file explorer" | "file manager" | "utforskaren" | "utforskare" | "filer" | "filutforskaren" | "filhanteraren" => {
            "files"
        }
        "system settings" | "system preferences" | "inställningar" | "inställningarna" => "settings",
        "photo booth" | "kamera" | "kameran" => "camera",
        "musik" | "musiken" => "music",
        "miniräknaren" | "miniräknare" | "kalkylatorn" | "kalkylator" => "calculator",
        "anteckningar" | "anteckningsblock" => "notepad",
        "kalender" | "kalendern" => "calendar",
        "mejl" | "mejlen" | "mailen" | "epost" | "e-post" | "eposten" | "e-posten" => "mail",
        "skrivbordet" | "skrivbord" => "desktop",
        "hämtade filer" | "nedladdade filer" | "nedladdningar" | "nedladdningarna" | "hämtningar" => "downloads",
        "dokument" | "dokumenten" => "documents",
        "bilder" | "bilderna" | "bildmappen" => "pictures",
        "videor" | "videorna" | "filmer" | "filmerna" | "videoklipp" => "videos",
        "musikmappen" => "music folder",
        "papperskorgen" | "papperskorg" => "recycle bin",
        "terminalen" => "terminal",
        _ => return None,
    })
}

fn map_app_name(text: &str) -> String {
    let lowered = text.trim().to_lowercase();
    let collapsed = collapse_ws(&lowered);
    let name = collapsed.strip_suffix(".app").or_else(|| collapsed.strip_suffix(".exe")).unwrap_or(&collapsed);
    if let Some(usual) = usual_name(name) {
        return usual.into();
    }
    // “My files”, “the calculator app” and “mappen Bilder” say no more than one word does.
    let says_folder = name.split(' ').any(|w| matches!(w, "folder" | "mappen"));
    const NOTHING: [&str; 11] = ["my", "the", "min", "mitt", "mina", "app", "appen", "program", "programmet", "folder", "mappen"];
    let rest = name.split(' ').filter(|w| !NOTHING.contains(w)).collect::<Vec<_>>().join(" ");
    // “Kameraappen” is one word in Swedish.
    let rest = rest.strip_suffix("appen").unwrap_or(&rest);
    match usual_name(rest).unwrap_or(rest) {
        // Music is an app, unless someone says that it isn't.
        "music" if says_folder => "music folder".into(),
        usual if is_folder(usual) || (!says_folder && is_program_or_win_app(usual)) => usual.into(),
        _ => name.into(),
    }
}

pub fn map_app_name_pub(text: &str) -> String {
    map_app_name(text)
}

/// What a person sees instead of one of Glide's own names (`usual_name`).
pub fn shown_name(name: &str) -> &str {
    let (english, swedish) = match name {
        "files" => ("File Explorer", "Utforskaren"),
        "browser" => ("the browser", "webbläsaren"),
        "settings" => ("Settings", "Inställningar"),
        "camera" => ("Camera", "Kamera"),
        "music" => ("music", "musik"),
        "calculator" => ("Calculator", "Kalkylatorn"),
        "notes" | "notepad" => ("Notepad", "Anteckningar"),
        "calendar" => ("the calendar", "kalendern"),
        "mail" => ("mail", "mejlen"),
        "desktop" => ("the desktop", "skrivbordet"),
        "downloads" => ("Downloads", "Hämtade filer"),
        "documents" => ("Documents", "Dokument"),
        "pictures" => ("Pictures", "Bilder"),
        "videos" => ("Videos", "Videor"),
        "music folder" => ("the music folder", "musikmappen"),
        "recycle bin" => ("the recycle bin", "papperskorgen"),
        _ => return name,
    };
    t(english, swedish)
}

/// Long names that speech-to-text often gets a letter or two wrong in.
const OFTEN_MISHEARD: [&str; 13] = [
    "anteckningar", "anteckningsblock", "utforskaren", "inställningar", "miniräknaren",
    "kalkylatorn", "nedladdningar", "hämtade filer", "papperskorgen", "aktivitetshanteraren",
    "kontrollpanelen", "ljudinspelaren", "skärmklippverktyget",
];

/// The name someone meant, when a long one was heard almost right, such as
/// “antekningar”. Short names are too alike to guess.
pub fn heard_app(name: &str) -> String {
    let lower = collapse_ws(&name.trim().to_lowercase());
    // “Anteckningen” is a note, and not a misheard “Anteckningar”. And someone may well mean
    // “ljudspelaren”, which is only two letters from “Ljudinspelaren”.
    let another = lower.ends_with("ning") || lower.ends_with("ningen") || lower == "ljudspelaren";
    let near = |known: &&&str| {
        !another && lower.chars().count() >= 10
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

/// Programs where any command can be written, script hosts/files, or tools that change Windows itself.
pub fn is_shell(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    const SCRIPT_EXTS: &[&str] = &[
        ".bat", ".cmd", ".ps1", ".psm1", ".vbs", ".vbe", ".js", ".jse", ".wsf", ".hta", ".com", ".scr", ".msc",
    ];
    if SCRIPT_EXTS.iter().any(|ext| lower.ends_with(ext)) {
        return true;
    }
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    matches!(
        stem,
        "cmd"
            | "powershell"
            | "powershell_ise"
            | "git-bash"
            | "git-cmd"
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
            | "zsh"
            | "fish"
            | "nu"
            | "wsl"
            | "conhost"
            | "openconsole"
            | "mintty"
            | "conemu"
            | "cmder"
            | "alacritty"
            | "wezterm"
            | "kitty"
            | "warp"
            | "ghostty"
            | "iterm"
            | "hyper"
            | "tabby"
            | "rio"
            | "putty"
            | "node"
            | "deno"
            | "bun"
            | "pythonw"
            | "mmc"
            | "msiexec"
            | "forfiles"
            | "pcalua"
            | "msconfig"
            | "regedit"
            | "regedt32"
            | "reg"
            | "schtasks"
            | "net"
            | "net1"
            | "sc"
            | "diskpart"
            | "format"
            | "terminal"
            | "windows terminal"
            | "windowsterminal"
            | "wt"
    )
}

/// True when `name` can be the name of an app. Never a path, an address or a
/// shell. It's only looked up among what is installed, so what someone may call
/// an app matters more than what a shell makes of it.
pub fn is_safe_app_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 80
        && !is_shell(trimmed)
        // “The Witcher 3: Wild Hunt”. In an address and a path, no space comes after it.
        && trimmed.replace(": ", " ").chars().all(|c| {
            c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '+' | '(' | ')' | '&' | ',' | '!' | '#' | '\'' | '’' | '–' | '®' | '™')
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
    is_for_sound(s) || cmd_regexes().chord_only.is_match(s)
}

fn is_folder(name: &str) -> bool {
    matches!(name, "desktop" | "downloads" | "documents" | "pictures" | "videos" | "music folder" | "recycle bin")
}

/// “Starta musiken” and “start the timer” aren't about opening the app that has it.
const STARTS_ITSELF: [&str; 11] = [
    "music", "clock", "klocka", "klockan", "timer", "timern", "alarm", "alarmet", "stopwatch", "tidtagarur", "tidtagaruret",
];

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
        if ["skrolla ", "scrolla ", "rulla "].iter().any(|word| text.starts_with(word)) {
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
        "rulla nedåt" | "skrolla ner" | "scrolla ner" => ("down", false),
        "rulla uppåt" | "skrolla upp" | "scrolla upp" => ("up", false),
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
    let begins = |words: &[&str]| words.iter().any(|word| text.starts_with(word));
    // “Starta Spotify” means the same.
    let starts = begins(&["start ", "launch "]) || (swedish && begins(&["starta "]));
    let opens = starts || begins(&["open "]) || (swedish && begins(&["öppna "]));
    if let Some(cap) = re.open_cmd.captures(&text).filter(|_| opens) {
        let kind = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        let is_app = kind == "app" || kind == "appen";
        let is_fld = kind == "folder" || kind == "mappen";
        let name = map_app_name(&if is_fld { format!("{} {kind}", &cap[1]) } else { cap[1].to_string() });
        let app_allowed = is_program_or_win_app(&name)
            || is_safe_app_name(&name)
            || (allow_all && is_valid_unrestricted_app_name(&name));
        // “Open Chrome and look for…” is a longer request, not one app.
        let one_app = !name.split(' ').any(begins_next_part) || crate::app_index::is_installed(&name);
        let can_start = !is_folder(&name) && !is_fld && !STARTS_ITSELF.contains(&name.as_str());
        if one_app && (!starts || can_start) && ((!is_app && is_folder(&name)) || (!is_fld && app_allowed)) {
            return Some(StepOut::Open(name));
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
                // In a call, “press mute” is about the button there.
                if press != "mute" && is_chord_only(&press) {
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
    in_two_parts(text, language, allow_all).map(|(part, _)| part)
}

/// What is to be done after the first part, such as “klicka på Spara” in “skrolla ner och klicka på Spara”. Not
/// when it may be something to answer: “och läs upp det”.
pub fn rest_to_do(text: &str, language: &str, allow_all: bool) -> Option<String> {
    let after_a_click = || {
        click_so_far(text, false)?;
        let words: Vec<&str> = text.split_whitespace().collect();
        let next = |word: &&str| begins_next_part(&word.trim_matches(|c: char| c.is_ascii_punctuation()).to_lowercase());
        let rest = words.into_iter().skip_while(|word| !next(word)).skip_while(next).collect::<Vec<_>>().join(" ");
        Some((String::new(), rest))
    };
    let (_, rest) = in_two_parts(text, language, allow_all).or_else(after_a_click)?;
    let first = rest.split_whitespace().next()?.to_lowercase();
    let does = matches!(
        first.trim_matches(|c: char| !c.is_alphanumeric()),
        "klicka" | "dubbelklicka" | "högerklicka" | "tryck" | "skriv" | "välj" | "markera" | "öppna" | "stäng" | "sök" | "fyll" | "dra"
            | "click" | "press" | "type" | "write" | "select" | "choose" | "open" | "close" | "search" | "fill" | "drag"
    );
    does.then_some(rest)
}

/// Comes first in the hint with the names on the screen, so that a hint that is given back is about nothing.
pub fn no_name(swedish: bool) -> &'static str {
    if swedish { "rutan" } else { "the box" }
}

/// What someone wants clicked, in a sentence that is still being said. `paused` when they have just stopped, so the words
/// may be all of it. Otherwise something has to come after them that shows it. Only the name on it: which one
/// of several it is, or where, is something for the AI, which sees them.
pub fn click_so_far(text: &str, paused: bool) -> Option<String> {
    let said = spoken(text);
    // Whisper often leaves out a letter.
    let name = ["klicka på ", "klika på ", "klikar på ", "click on ", "click "].iter().find_map(|begins| said.strip_prefix(begins))?;
    let words: Vec<&str> = name.split_whitespace().collect();
    let plain = |word: &str| word.trim_matches(|c: char| c.is_ascii_punctuation()).to_lowercase();
    let end = words.iter().position(|word| begins_next_part(&plain(word)));
    let part = &words[..end.or_else(|| paused.then_some(words.len()))?];
    // Whisper may go on with the names that it got as a hint, and puts commas between them.
    let in_one = part.iter().all(|word| !word.contains([',', '.', '?', '!', ';', ':']) || word.ends_with('.'));
    let says_no = part.iter().any(|word| matches!(plain(word).as_str(), "inte" | "aldrig" | "not" | "never"));
    let name = part.join(" ").trim_end_matches('.').to_string();
    let is_a_name = (1..=6).contains(&part.len()) && name.chars().filter(|c| c.is_alphabetic()).count() >= 2 && name.chars().count() <= 60;
    let is_the_hint = [true, false].iter().any(|swedish| name == no_name(*swedish));
    (in_one && !says_no && is_a_name && !is_the_hint).then_some(name)
}

/// Whether all of it is to scroll down or up, and nothing more.
pub fn only_scrolls(text: &str, language: &str) -> bool {
    matches!(parse_local(text, language), Some(StepOut::Scroll(_)))
}

/// The first part, and what comes after it.
fn in_two_parts(text: &str, language: &str, allow_all: bool) -> Option<(String, String)> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let plain = |word: &str| {
        word.trim_matches(|c: char| c.is_ascii_punctuation()).to_lowercase()
    };
    for (i, word) in words.iter().enumerate().skip(1) {
        // A comma says nothing. Speech-to-text puts them anywhere, and makes “Öppna Chrome,
        // klick, verktyget” of “öppna Skärmklippverktyget”.
        if !begins_next_part(&plain(word)) {
            continue;
        }
        let part = words[..i].join(" ");
        let part = part.trim_end_matches([',', '.', ';']);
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
        let rest = words[i..].iter().skip_while(|word| begins_next_part(&plain(word))).copied().collect::<Vec<_>>().join(" ");
        return harmless.then(|| (part.to_string(), rest));
    }
    None
}

/// How far to scroll for a sentence that is still being said, down or up (less than zero). `paused` when they
/// have just stopped, so the words may be all of it. Otherwise something has to come after them that shows it: “skrolla
/// ner i listan” is about a list. A number may be a part of “tre gånger”.
pub fn scroll_so_far(text: &str, language: &str, paused: bool) -> Option<i32> {
    let far = |part: &str| match parse_local(part, language)? {
        StepOut::Scroll(dy) if !part.contains(|c: char| c.is_ascii_digit()) => Some(dy),
        _ => None,
    };
    first_part(text, language, false).and_then(|part| far(&part)).or_else(|| paused.then(|| far(text)).flatten())
}

/// What someone asks to have opened, by the name they gave it: “ljudspelaren” in “okej, kan du öppna
/// ljudspelaren åt mig och spela in något”.
pub fn asked_to_open(text: &str, language: &str, allow_all: bool) -> Option<String> {
    const SMALL: [&str; 7] = [" åt mig", " för mig", " for me", " nu", " now", " igen", " again"];
    let opens = |text: &str| match parse_local_with_options(text, language, allow_all)? {
        StepOut::Open(name) => Some(SMALL.iter().find_map(|end| name.strip_suffix(end)).map_or(name.clone(), map_app_name)),
        _ => None,
    };
    let part = |text: &str| opens(text).or_else(|| opens(&first_part(text, language, allow_all)?));
    let goes_on = |name: &String| [". ", "! ", "? "].iter().any(|end| name.contains(end));
    let piece = || text.split([',', '.', '!', '?', ';']).find_map(|piece| part(piece.trim()));
    // All of it first, since “svt.se” and “paint.net” have a full stop in them. But another sentence
    // is no part of a name.
    let all = part(text);
    all.clone().filter(|name| !goes_on(name)).or_else(piece).or(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_someone_asks_to_have_opened_is_known_by_the_name_they_gave() {
        for (said, name) in [
            ("Öppna ljudspelaren.", Some("ljudspelaren")),
            ("Kan du öppna ljudspelaren åt mig?", Some("ljudspelaren")),
            ("öppna ljudspelaren och spela in något", Some("ljudspelaren")),
            ("Okej, öppna ljudspelaren nu. Spela in något.", Some("ljudspelaren")),
            ("Öppna ljudspelaren. Spela in något.", Some("ljudspelaren")),
            ("Öppna ljudspelaren! Kan du spela in något?", Some("ljudspelaren")),
            ("Nej, öppna ljudspelaren, tack.", Some("ljudspelaren")),
            ("Öppna svt.se", Some("svt.se")),
            ("Starta Spotify", Some("spotify")),
            ("Open the sound recorder for me, please", Some("sound recorder")),
            ("Öppna kalkylatorn åt mig", Some("calculator")),
            ("Spela något lugnt", None),
            ("Klicka på Öppna", None),
            ("Skriv öppna ljudspelaren", None),
        ] {
            assert_eq!(asked_to_open(said, "auto", true).as_deref(), name, "{said}");
        }
    }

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
    fn an_app_can_be_started_too() {
        for (said, does) in [
            ("starta Spotify", "open spotify"),
            ("Kan du starta kalkylatorn?", "open calculator"),
            ("start Chrome", "open chrome"),
            ("Launch the calculator app", "open calculator"),
            // Not to open the app or the folder with it.
            ("starta musiken", "ask the AI"),
            ("start my music", "ask the AI"),
            ("Start the timer", "ask the AI"),
            ("starta klockan", "ask the AI"),
            ("starta bilderna", "ask the AI"),
            ("starta mappen Bilder", "ask the AI"),
        ] {
            assert_eq!(shown(said), does, "{said}");
        }
        assert!(parse_local("starta Spotify", "en").is_none(), "that is Swedish");
    }

    /// “Press Next” is about the button, and so may “press mute” be, in a call.
    #[test]
    fn what_may_be_a_button_goes_to_the_ai() {
        for button in ["press next", "Press Next.", "press mute", "press play", "press stop"] {
            assert_eq!(shown(button), "ask the AI", "{button}");
        }
        assert_eq!(shown("press page down"), "press pagedown");
        assert_eq!(shown("press volume up"), "press volumeup");
        // One press is 2 percent.
        for more in ["press volume down 20%", "press volume up 5", "press volume up 5 times"] {
            assert_eq!(shown(more), "ask the AI", "{more}");
        }
    }

    #[test]
    fn stop_is_heard_however_someone_says_it() {
        for stop in [
            "stop", "Stopp!", "stop listening", "Sluta.", "sluta lyssna", "avbryt", "stopp, stopp!", "Nej, stopp!", "Stoppa!",
            "Glide, stanna nu", "please stop now", "STOPP",
        ] {
            assert!(spoken_stop(stop), "{stop}");
        }
        for not in ["klicka på Avbryt", "stoppa musiken", "stop the timer", "nej", "Glide", "", "nonstop", "vänta", "tack"] {
            assert!(!spoken_stop(not), "{not}");
        }
        for all in ["Sluta lyssna", "stop listening, please", "Glide, sluta lyssna nu!"] {
            assert!(stops_listening(all), "{all}");
        }
        for only_the_job in ["stopp", "Nej, sluta!", "Stopp, lyssna!", "Nej, stopp! Lyssna nu!", "Lyssna! Stopp!", "sluta lyssna på musiken", "lyssna"] {
            assert!(!stops_listening(only_the_job), "{only_the_job}");
        }
    }

    #[test]
    fn a_long_name_heard_almost_right_is_put_right() {
        for heard in ["antekningar", "Anteknningar", "antäckningar", "Anteckningar"] {
            assert_eq!(heard_app(heard), "notepad", "{heard}");
        }
        // This is what Whisper really makes of them.
        for (heard, meant) in [
            ("hemtade filer", "downloads"), ("Papperskornien", "recycle bin"), ("aktivitetshandelaren", "aktivitetshanteraren"),
            ("ljudinspillaren", "ljudinspelaren"), ("skärmflipverktyget", "skärmklippverktyget"), ("kalkilatorn", "calculator"),
        ] {
            assert_eq!(heard_app(heard), meant, "{heard}");
        }
        for other in ["Chrome", "kronor", "notepaf", "Visual Studio Code", "antagningar"] {
            assert_eq!(heard_app(other), other);
        }
    }

    /// “Öppna anteckningen och läs upp den” is about a note on the screen, and not Notepad.
    #[test]
    fn one_of_them_is_not_a_misheard_name_for_all_of_them() {
        for one in ["anteckningen", "nedladdningen", "nedladdning", "inställningen", "ljudspelaren"] {
            assert_eq!(heard_app(one), one);
        }
    }

    #[test]
    fn a_name_is_the_same_with_words_that_say_nothing() {
        for (said, name) in [
            ("My files", "files"),
            ("mina filer", "files"),
            ("Files app", "files"),
            ("the Documents folder", "documents"),
            ("mappen Hämtade filer", "downloads"),
            ("Kameraappen", "camera"),
            ("explorer.exe", "explorer"),
            ("Musik", "music"),
            ("the music app", "music"),
            ("Music folder", "music folder"),
            ("musikmappen", "music folder"),
            ("Papperskorgen", "recycle bin"),
            // Not something Glide knows, so it's left as it is.
            ("My Little Pony", "my little pony"),
            ("projects folder", "projects folder"),
            ("the app", "the app"),
        ] {
            assert_eq!(map_app_name(said), name, "{said}");
        }
        assert_eq!(shown("öppna papperskorgen"), "open recycle bin");
        assert_eq!((shown_name("recycle bin"), shown_name("Spotify")), ("the recycle bin", "Spotify"));
        assert_eq!(shown("open my music folder"), "open music folder");
        assert_eq!(shown("open the projects folder"), "ask the AI");
    }

    #[test]
    fn the_rest_is_known_when_it_is_something_to_do() {
        let rest = |text: &str| rest_to_do(text, "sv", false);
        for (said, then) in [
            ("Scrolla ner och klicka på skriv ut rapporten.", "klicka på skriv ut rapporten."),
            ("Öppna Chrome och sen sök efter väder", "sök efter väder"),
            ("Scroll down and then click Save", "click Save"),
            ("Klicka på Nästa och skriv hej.", "skriv hej."),
        ] {
            assert_eq!(rest(said).as_deref(), Some(then), "{said}");
        }
        for not in ["Skrolla ner.", "Skrolla ner och läs upp det.", "Skrolla ner och", "Klicka på Spara", "Klicka på Spara och läs upp det", "Skrolla ner och berätta vad du ser"] {
            assert_eq!(rest(not), None, "{not}");
        }
    }

    /// This is what Whisper really makes of them.
    #[test]
    fn a_click_is_known_before_the_sentence_ends() {
        for (said, name) in [
            ("Klicka på Nästa.", "nästa"), ("Klika på Läs mer.", "läs mer"), ("Klikar på Kunder.", "kunder"), ("Kan du klicka på Rapporter?", "rapporter"),
            ("Klicka på fliken infoga.", "fliken infoga"), ("Click Next.", "next"), ("Click on Reports.", "reports"),
        ] {
            assert_eq!(click_so_far(said, true).as_deref(), Some(name), "{said}");
            assert_eq!(click_so_far(said, false), None, "{said}: they still talk");
        }
        for paused in [false, true] {
            assert_eq!(click_so_far("Klicka på Arkiv och välj Spara som.", paused).as_deref(), Some("arkiv"));
            for not in [
                // It gives back the hint.
                "Klicka på Hem, Produkter,", "Klicka på rutan, Översikt.", "Klicka på rutan.", "Click the box.", "Klicka på.", "Klicka.",
                "Klicka på 3", "Klicka inte på Nästa och", "Klicka på Nästa. Nej, Avbryt.", "Klicka på nästa, inte avbryt.", "Tryck på Nästa", "Berätta hur man klickar på Nästa och",
                "Skrolla ner och klicka på Nästa.", "Klicka på den lilla blå knappen längst ner i hörnet.", "",
            ] {
                assert_eq!(click_so_far(not, paused), None, "{not}");
            }
        }
    }

    /// This is what Whisper really makes of them.
    #[test]
    fn a_scroll_is_known_before_the_sentence_ends() {
        for (said, dy) in [
            ("Skrolla ner.", 600), ("Scrolla ner.", 600), ("Skrolla upp.", -600), ("Skrolla ner lite.", 200), ("Skrolla ner åt.", 600), ("Skrolla neråt.", 600),
            ("Skrolla längre ner.", 600), ("Skrolla ner lite till.", 200), ("Kan du scrolla ner?", 600), ("Scroll down.", 600),
        ] {
            assert_eq!(scroll_so_far(said, "sv", true), Some(dy), "{said}");
            assert_eq!(scroll_so_far(said, "sv", false), None, "{said}: they still talk");
        }
        for paused in [false, true] {
            assert_eq!(scroll_so_far("Skrolla ner och klicka på Spara.", "sv", paused), Some(600));
            assert_eq!(scroll_so_far("Skrolla upp lite och", "sv", paused), Some(-200));
            for not in [
                "Skrolla ner i listan.", "Skrolla ner till Karen Eek.", "Skrolla längs ner.", "Skrolla ner 3.", "Skrolla ner 3 och", "Skrolla inte ner och",
                "Berätta hur man skrollar ner.", "Öppna Chrome och skrolla ner.", "www.skrolla.com", "Skrolla.", "Skriv skrolla ner.", "Vad står det här?", "",
            ] {
                assert_eq!(scroll_so_far(not, "sv", paused), None, "{not}");
            }
        }
        assert_eq!(scroll_so_far("Skrolla ner.", "en", true), None);
    }

    /// Any command can be written there.
    #[test]
    fn a_terminal_is_a_shell_whatever_it_is_called() {
        for shell in ["terminal", "Windows Terminal", "wt", "wt.exe", "WindowsTerminal.exe", "cmd", "PowerShell", "conhost", "mintty.exe"] {
            assert!(is_shell(shell) && !is_safe_app_name(shell), "{shell}");
        }
        assert!(!is_shell("Terminalia") && !is_shell("wtf"));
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
            ("Starta Spotify och spela", "Starta Spotify"),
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
            // What Whisper heard of “öppna Skärmklippverktyget” and “öppna Visual Studio Code”.
            "Öppna Chrome, klick, verktiget.",
            "Öppna visual, studio.",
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
