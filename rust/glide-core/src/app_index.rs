//! Everything that can be opened by its name, and which of it someone means.
//!
//! The names come from
//! 1. the Start menu, exactly as Windows shows it: every installed app, from the
//!    Store or not, in the language of Windows (`shell:AppsFolder`)
//! 2. shortcuts on the desktop
//! 3. what comes with Windows but may be missing in the Start menu
//! 4. the registry, `App Paths` and `Uninstall`
//! 5. programs on `PATH`, which only count when the name is exactly right
//!
//! Shells and the like can only be opened with `allow_all`.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

/// How something is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppTarget {
    /// An app in the Start menu, by the id Windows has for it.
    StartMenu(String),
    /// A shortcut on the desktop.
    Shortcut(PathBuf),
    Exe(PathBuf),
}

/// Where a name comes from. The first ones say best what someone means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    StartMenu,
    Desktop,
    /// Called what their files are, so only the whole name counts.
    AppPaths,
    Uninstall,
    /// Mostly tools for a terminal, so only an exact name counts.
    Path,
}

#[derive(Debug, Clone)]
pub struct AppEntry {
    /// The name as Windows shows it.
    pub name: String,
    /// Every name it goes by, such as “Klocka”, “Windows Alarms” and “clock”.
    names: Vec<Name>,
    pub target: AppTarget,
    /// Its program file, to recognise its windows by.
    pub exe: Option<PathBuf>,
    pub source: Source,
    /// Its shortcut tells the program more than to start.
    has_arguments: bool,
    /// Another app's shortcut leads to the same program, and this one's tells it what to
    /// do. Then a window of that program may well be the other one's.
    pub one_of_several: bool,
}

impl AppEntry {
    pub fn new(name: &str, target: AppTarget, exe: Option<PathBuf>, source: Source) -> Self {
        let name = name.trim().to_string();
        let mut names = vec![Name::new(&name)];
        let exe = exe.or_else(|| match &target {
            AppTarget::Exe(path) => Some(path.clone()),
            _ => None,
        });
        if let AppTarget::StartMenu(id) = &target {
            names.extend(package_name(id).map(|name| Name::new(&name)));
        }
        let mut entry = Self { name, names, target, exe, source, has_arguments: false, one_of_several: false };
        let also = also_called(&entry);
        entry.names.extend(also.iter().map(|name| Name::new(name)));
        entry
    }

    /// An app that a shortcut leads to.
    #[cfg(windows)]
    fn of_link(name: &str, target: AppTarget, link: Option<crate::shell::Link>, source: Source) -> Self {
        let has_arguments = link.as_ref().is_some_and(|link| link.has_arguments);
        Self { has_arguments, ..Self::new(name, target, link.map(|link| link.to), source) }
    }

    /// The id Windows gives the app and its windows (AppUserModelID).
    pub fn id(&self) -> Option<&str> {
        match &self.target {
            AppTarget::StartMenu(id) => Some(id),
            _ => None,
        }
    }

    /// The program file's name, such as `spotify.exe`.
    pub fn exe_name(&self) -> Option<String> {
        self.exe.as_deref().and_then(file_name)
    }

    /// Every name it goes by, in small letters.
    pub fn called(&self) -> impl Iterator<Item = String> + '_ {
        self.names.iter().map(|name| name.words.join(" "))
    }

    /// Its program file is called this, and starts nothing else.
    fn is_program(&self, whole: &str) -> bool {
        let file = self.exe_name().filter(|_| !self.has_arguments);
        file.and_then(|file| file.strip_suffix(".exe").map(norm_alnum)).is_some_and(|program| program == whole)
    }

    /// Add the names its shortcuts' files have, when Windows shows another.
    fn also_called(&mut self, shown_and_file: &[(String, String)]) {
        let its = shown_and_file.iter().filter(|(shown, _)| *shown == self.name);
        self.names.extend(its.map(|(_, file)| Name::new(file)));
    }

    /// Its program file isn't there any more. The app has been removed, or moved
    /// by an update.
    fn is_gone(&self) -> bool {
        self.exe.as_deref().is_some_and(|exe| exe.is_absolute() && matches!(exe.try_exists(), Ok(false)))
    }
}

fn file_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_str()?.to_lowercase())
}

/// Other names for what comes with Windows and for a few common apps, so that
/// they can be opened in both languages whatever language Windows has. First
/// comes the name of its program file, or how the app's id begins.
const ALSO_CALLED: &[(&str, &[&str])] = &[
    ("microsoft.windowsalarms_", &["klocka", "alarm", "timer", "tidtagarur", "clock", "alarms", "stopwatch"]),
    ("microsoft.windowscalculator_", &["kalkylator", "miniräknare", "calculator", "calc"]),
    ("microsoft.windowscamera_", &["kamera", "camera"]),
    ("microsoft.bingweather_", &["väder", "vädret", "weather"]),
    ("microsoft.bingnews_", &["nyheter", "news"]),
    ("microsoft.screensketch_", &["skärmklippverktyget", "skärmklipp", "klippverktyget", "snipping tool", "snip & sketch"]),
    ("microsoft.windowssoundrecorder_", &["ljudinspelaren", "röstinspelaren", "sound recorder", "voice recorder"]),
    ("microsoft.yourphone_", &["telefonlänk", "din telefon", "phone link", "your phone"]),
    ("microsoft.zunemusic_", &["mediespelare", "mediaspelare", "media player", "groove"]),
    ("microsoft.windows.photos_", &["foton", "foto", "photos"]),
    ("microsoft.onedrive.photos_", &["foton", "foto", "photos"]),
    ("microsoft.windowsstore_", &["microsoft store", "store", "butiken", "app store", "windows store"]),
    ("microsoft.gamingapp_", &["xbox"]),
    ("microsoft.microsoftstickynotes_", &["fästisar", "fästlappar", "sticky notes"]),
    ("microsoft.todos_", &["att göra", "to do", "todo"]),
    ("microsoft.outlookforwindows_", &["outlook", "nya outlook", "new outlook"]),
    ("microsoft.windowsnotepad_", &["anteckningar", "anteckningsblock", "notepad"]),
    ("microsoft.paint_", &["paint", "ms paint", "mspaint"]),
    ("microsoft.windowsterminal_", &["terminal", "windows terminal"]),
    ("microsoft.windowsmaps_", &["kartor", "maps"]),
    ("microsoft.microsoftsolitairecollection_", &["patiens", "harpan", "solitaire"]),
    ("microsoft.copilot_", &["copilot"]),
    ("microsoft.sechealthui_", &["windows-säkerhet", "windows security", "windows defender"]),
    ("microsoft.gethelp_", &["få hjälp", "get help"]),
    ("microsoftcorporationii.quickassist_", &["snabbhjälp", "quick assist"]),
    ("clipchamp.clipchamp_", &["clipchamp", "videoredigerare", "video editor"]),
    ("windows.immersivecontrolpanel_", &["inställningar", "settings", "windows settings"]),
    ("microsoft.windows.explorer", &[
        "utforskaren", "filutforskaren", "file explorer", "windows explorer", "explorer", "den här datorn", "min dator",
        "this pc", "my computer",
    ]),
    ("microsoft.windows.controlpanel", &["kontrollpanelen", "control panel"]),
    ("msteams_", &["teams"]),
    ("5319275a.whatsappdesktop_", &["whatsapp"]),
    ("taskmgr.exe", &["aktivitetshanteraren", "task manager"]),
    ("mstsc.exe", &["fjärrskrivbord", "remote desktop", "remote desktop connection", "fjärrskrivbordsanslutning"]),
    ("osk.exe", &["skärmtangentbordet", "on-screen keyboard"]),
    ("magnify.exe", &["förstoringsglaset", "magnifier"]),
    ("narrator.exe", &["skärmläsaren", "narrator"]),
    ("charmap.exe", &["teckenuppsättning", "character map"]),
    ("cleanmgr.exe", &["diskrensning", "disk cleanup"]),
    ("dfrgui.exe", &["defragmentera", "defragment"]),
    ("msinfo32.exe", &["systeminformation", "system information"]),
    ("msconfig.exe", &["systemkonfiguration", "system configuration"]),
    ("regedit.exe", &["registereditorn", "registry editor", "regedit"]),
    ("services.msc", &["tjänster", "services"]),
    ("compmgmt.msc", &["datorhantering", "computer management"]),
    ("devmgmt.msc", &["enhetshanteraren", "device manager"]),
    ("diskmgmt.msc", &["diskhantering", "disk management"]),
    ("eventvwr.msc", &["loggboken", "event viewer"]),
    ("taskschd.msc", &["schemaläggaren", "task scheduler"]),
    ("mspaint.exe", &["paint"]),
    ("snippingtool.exe", &["skärmklippverktyget", "snipping tool"]),
    // Many shortcuts lead to cmd.exe. This is the one that comes with Windows.
    ("{1ac14e77-02e7-4e5d-b744-2eb1ae5198b7}\\cmd.exe", &["cmd", "kommandotolken", "command prompt"]),
    ("chrome.exe", &["chrome"]),
    ("msedge.exe", &["edge"]),
    ("firefox.exe", &["firefox"]),
    ("brave.exe", &["brave"]),
    ("winword.exe", &["word"]),
    ("excel.exe", &["excel"]),
    ("powerpnt.exe", &["powerpoint"]),
    ("outlook.exe", &["outlook", "outlook classic"]),
    ("code.exe", &["vscode", "vs code", "visual studio code"]),
];

fn also_called(entry: &AppEntry) -> &'static [&'static str] {
    let id = entry.id().unwrap_or_default().to_lowercase();
    let exe = entry.exe_name().unwrap_or_default();
    ALSO_CALLED
        .iter()
        .find(|(key, _)| match key.ends_with(".exe") || key.ends_with(".msc") {
            true if !key.starts_with('{') => exe == *key,
            _ => id.starts_with(key),
        })
        .map_or(&[], |(_, names)| names)
}

/// The name in the id of an app from the Store: “Windows Alarms” in
/// `Microsoft.WindowsAlarms_8wekyb3d8bbwe!App`. It's the same in every language.
fn package_name(id: &str) -> Option<String> {
    let (family, _) = id.split_once('!')?;
    let last = family.split('_').next()?.rsplit('.').next()?;
    let mut name = String::with_capacity(last.len() + 4);
    let mut before = ' ';
    for c in last.chars() {
        if c.is_uppercase() && before.is_lowercase() {
            name.push(' ');
        }
        name.push(c);
        before = c;
    }
    (!name.is_empty()).then_some(name)
}

/// A name, split up so that two can be compared.
#[derive(Debug, Clone, Default)]
struct Name {
    /// Letters and digits only.
    whole: String,
    words: Vec<String>,
    /// The words that tell which app it is.
    telling: Vec<String>,
}

/// Words that many names have and that don't tell one app from another.
const FILLER: [&str; 35] = [
    "app", "appen", "application", "applikation", "applikationen", "program", "programmet", "the", "my", "min",
    "mitt", "mina", "microsoft", "ms", "windows", "google", "adobe", "mozilla", "desktop", "browser", "webbläsare",
    "webbläsaren", "client", "klient", "bit", "for",
    // “Open it” is about something on the screen.
    "den", "det", "här", "där", "denna", "detta", "this", "that", "it",
];

/// Words that only hold a name together.
const SMALL: [&str; 18] = [
    "of", "and", "to", "in", "on", "with", "a", "an", "och", "för", "till", "i", "på", "med", "av", "att", "en", "ett",
];

fn is_number(word: &str) -> bool {
    matches!(word, "x64" | "x86" | "64bit" | "32bit") || word.chars().all(|c| c.is_ascii_digit())
}

/// Whether a word tells one app from another.
fn tells(word: &str) -> bool {
    !FILLER.contains(&word) && !SMALL.contains(&word) && !is_number(word)
}

impl Name {
    fn new(text: &str) -> Self {
        // “Notepad++” isn't “Notepad”, however someone says it.
        let text = text.to_lowercase().replace(" plus plus", "++");
        let words: Vec<String> = text
            .split(|c: char| !c.is_alphanumeric() && c != '+')
            .filter(|word| !word.is_empty())
            .map(str::to_string)
            .collect();
        let telling = words.iter().filter(|w| tells(w)).cloned().collect();
        Self { whole: words.concat(), words, telling }
    }

    fn numbers(&self) -> Vec<u32> {
        self.words.iter().filter_map(|w| w.parse().ok()).collect()
    }
}

/// “rufus” in “the Rufus app”. `None` when no word tells what it is.
pub fn without_filler(text: &str) -> Option<String> {
    let name = Name::new(text);
    let words: Vec<&str> = name.words.iter().map(String::as_str).filter(|w| !FILLER.contains(w)).collect();
    (!name.telling.is_empty()).then(|| words.join(" "))
}

pub fn norm_alnum(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Bounded Damerau-Levenshtein distance (returns `None` if distance exceeds `max_dist`).
pub fn bounded_edit_distance(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let n = ac.len();
    let m = bc.len();
    if n.abs_diff(m) > max_dist {
        return None;
    }
    if n == 0 {
        return (m <= max_dist).then_some(m);
    }
    if m == 0 {
        return (n <= max_dist).then_some(n);
    }

    let mut prev2 = vec![0usize; m + 1];
    let mut prev1: Vec<usize> = (0..=m).collect();
    let mut curr = vec![0usize; m + 1];

    for i in 1..=n {
        curr[0] = i;
        let mut row_min = curr[0];
        for j in 1..=m {
            let cost = usize::from(ac[i - 1] != bc[j - 1]);
            let mut val = (prev1[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev1[j - 1] + cost);
            if i > 1 && j > 1 && ac[i - 1] == bc[j - 2] && ac[i - 2] == bc[j - 1] {
                val = val.min(prev2[j - 2] + 1);
            }
            curr[j] = val;
            if val < row_min {
                row_min = val;
            }
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(&mut prev2, &mut prev1);
        std::mem::swap(&mut prev1, &mut curr);
    }
    let dist = prev1[m];
    (dist <= max_dist).then_some(dist)
}

/// The same Swedish word with and without its ending: “klocka” and “klockan”.
fn same_but_for_ending(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    short.chars().count() >= 5
        && long.strip_prefix(short).is_some_and(|end| matches!(end, "n" | "en" | "t" | "et" | "na" | "erna"))
}

/// Below this an app is only something like what was asked for. It's named among the
/// closest, for someone to choose from, and never opened.
const CLOSE: i32 = 560;
/// From here on all the words are in the name, which is enough for “music”: that isn't
/// what an app is called, but what it's for.
const HAS_THE_WORDS: i32 = 300;
/// From here on the whole name is right. A word that is only part of a name could
/// be about anything.
const SURE: i32 = 940;

/// How well `name` is what someone means by `asked`. `None` when it isn't.
fn fit(asked: &Name, name: &Name) -> Option<i32> {
    if asked.whole.is_empty() || name.whole.is_empty() {
        return None;
    }
    if asked.whole == name.whole {
        return Some(1000);
    }
    if same_but_for_ending(&asked.whole, &name.whole) {
        return Some(980);
    }
    // “Väderappen” is one word in Swedish.
    if asked.whole.strip_suffix("appen").is_some_and(|app| app.chars().count() >= 3 && app == name.whole) {
        return Some(970);
    }
    // “Google” alone is no app, although many begin with it.
    if asked.telling.is_empty() {
        return None;
    }
    let (wants, has) = (asked.numbers(), name.numbers());
    let other_version = match wants.iter().all(|n| has.contains(n)) {
        true if has.len() == wants.len() => 0,
        true => 10,
        false => 60,
    };
    if asked.telling == name.telling {
        // “Verktyg” may be a menu, and isn't surely “Verktyg för Windows”.
        let more = name.words.iter().any(|w| SMALL.contains(&w.as_str()) && !asked.words.contains(w));
        return Some(960 - other_version - if more { 40 } else { 0 });
    }
    let extra = |more: usize, than: usize| 8 * more.saturating_sub(than).min(10) as i32;
    let left = extra(name.telling.len(), asked.telling.len()) + other_version;
    if begins(asked, name) {
        return Some(900 - left);
    }
    // “WoW” for “World of Warcraft”. Without a small word among them, the letters may
    // just as well stand for something else.
    if are_initials(asked, name) && name.words.iter().any(|w| SMALL.contains(&w.as_str()) || w == "the") {
        return Some(870);
    }
    // “VLC Player” for “VLC media player”. The first word says the most: “Access” isn't
    // “Voice Access”.
    let the_first = name.telling.first().is_some_and(|first| asked.telling.contains(first));
    if has_all_words(asked, name) && the_first && 2 * asked.telling.len() >= name.telling.len() {
        return Some(860 - left);
    }
    // “Spotify Free” for “Spotify”.
    if one_word_more(asked, name) {
        return Some(700);
    }
    if let Some(wrong) = wrong_letters(asked, name) {
        return Some(740 - 60 * wrong as i32);
    }
    something_like(asked, name).map(|score| score - left)
}

/// How much of the name there is in `asked`, when nobody can tell whether it's what is
/// meant. Always below `CLOSE`.
fn something_like(asked: &Name, name: &Name) -> Option<i32> {
    if has_all_words(asked, name) {
        return Some(460);
    }
    if are_initials(asked, name) {
        return Some(440);
    }
    if is_known(asked) {
        return None;
    }
    let (last, first) = asked.words.split_last()?;
    if last.chars().count() >= 3
        && name.words.len() >= asked.words.len()
        && name.words.starts_with(first)
        && name.words[first.len()].starts_with(last.as_str())
    {
        return Some(290);
    }
    let is_long = asked.telling.iter().map(|w| w.chars().count()).sum::<usize>() >= 5;
    if let ([word], true) = (asked.telling.as_slice(), is_long) {
        let wrong = name.telling.iter().filter(|w| w.chars().count() >= 5).filter_map(|w| slips(word, w)).min();
        if let Some(wrong) = wrong {
            return Some(240 - 40 * wrong as i32);
        }
    }
    (is_long && name.whole.contains(&asked.whole)).then_some(160)
}

/// When someone names a well-known app that isn't here, “WordPad” isn't what they
/// mean by “Word”.
fn is_known(asked: &Name) -> bool {
    crate::commands::is_known_app(&asked.words.join(" "))
}

fn has_all_words(asked: &Name, name: &Name) -> bool {
    asked.telling.iter().map(|w| w.chars().count()).sum::<usize>() >= 3 && asked.telling.iter().all(|w| name.words.contains(w))
}

fn are_initials(asked: &Name, name: &Name) -> bool {
    asked.words.len() == 1
        && name.words.len() >= 3
        && name.words.iter().filter_map(|w| w.chars().next()).collect::<String>() == asked.whole
}

/// How many letters are wrong in a name, when it's few enough for the same one, misspelled or
/// misheard.
fn wrong_letters(asked: &Name, name: &Name) -> Option<usize> {
    let wrong = slips(&asked.whole, &name.whole).or_else(|| slips(&asked.telling.concat(), &name.telling.concat()));
    // Another word is more than a slip: “om datorn” isn't “datorn”.
    let as_many = asked.telling.len() == name.telling.len();
    wrong.filter(|wrong| (*wrong < 2 || as_many) && !is_known(asked))
}

/// How many letters are wrong, when it's few enough for the same word.
fn slips(a: &str, b: &str) -> Option<usize> {
    let most = match a.chars().count() {
        0..=3 => return None,
        4..=7 => 1,
        _ => 2,
    };
    // A short word that begins with another letter is usually another word.
    let begins_alike = a.chars().next() == b.chars().next();
    bounded_edit_distance(a, b, most).filter(|_| begins_alike || a.chars().count() >= 7)
}

/// The first words of the name, also when they are written together: “7zip” for
/// “7-Zip File Manager”.
fn begins(asked: &Name, name: &Name) -> bool {
    let mut rest = asked.whole.as_str();
    for word in &name.words {
        match rest.strip_prefix(word.as_str()) {
            Some("") => return true,
            Some(left) => rest = left,
            None => return false,
        }
    }
    false
}

/// The whole name, apart from which version it is, and one word after it.
fn one_word_more(asked: &Name, name: &Name) -> bool {
    let name: Vec<&String> = name.words.iter().filter(|w| !is_number(w) && *w != "bit").collect();
    let is_it = |asked: &[String]| asked.len() == name.len() + 1 && asked.iter().zip(&name).all(|(a, b)| a == *b);
    let first = asked.words.iter().position(|w| tells(w)).unwrap_or(0);
    name.iter().any(|w| tells(w)) && (is_it(&asked.words) || is_it(&asked.words[first..]))
}

const COMES_ALONG: [&str; 19] = [
    "help", "hjälp", "readme", "manual", "manuals", "documentation", "docs", "website", "webbplats", "webben",
    "faq", "faqs", "license", "licens", "crashpad", "installer", "setup", "update", "updater",
];

/// What comes along with an app: help, a manual or a link to a website. Someone
/// who wants it says so.
fn comes_along(entry: &AppEntry) -> bool {
    let not_a_program = |file: String| {
        [".chm", ".txt", ".pdf", ".rtf", ".html", ".htm", ".url"].iter().any(|end| file.ends_with(end))
    };
    entry.id().is_some_and(|id| id.starts_with("http"))
        || entry.exe_name().is_some_and(not_a_program)
        || (entry.names[0].words.len() > 1 && entry.names[0].words.iter().any(|w| COMES_ALONG.contains(&w.as_str())))
}

/// What removes another program, such as “Uninstall VLC”. “Revo Uninstaller” is a program
/// of its own.
fn uninstalls(name: &str) -> bool {
    let words = Name::new(name).words;
    words.iter().any(|w| matches!(w.as_str(), "uninstall" | "avinstallera"))
        || words.first().is_some_and(|w| w.starts_with("uninstall") || w.starts_with("avinstaller"))
}

/// Someone who names a company means an app of theirs: “Google Photos” isn't
/// Microsoft's, and “Windows Update” isn't what updates a printer.
fn by_that_company(asked: &Name, entry: &AppEntry) -> bool {
    let company = |w: &&String| matches!(w.as_str(), "windows" | "microsoft" | "google" | "adobe" | "mozilla");
    asked.words.iter().filter(company).all(|word| {
        // Windows makes up ids for shortcuts, and they all say Microsoft. Its own
        // folder has other people's programs in it too.
        let id = entry.id().map(str::to_lowercase).filter(|id| !id.starts_with("microsoft.autogenerated"));
        let exe = entry.exe.as_deref().map(|p| p.to_string_lossy().to_lowercase()).filter(|p| !p.contains(r"\windows\"));
        let says = |word: &str| {
            [&id, &exe].into_iter().flatten().any(|text| text.contains(word))
                || entry.names.iter().any(|name| name.words.iter().any(|w| w == word))
        };
        says(word) || (word == "windows" && says("microsoft"))
    })
}

/// How well the best of an app's names fits. The first one is what people see.
fn best_fit(asked: &Name, entry: &AppEntry) -> Option<i32> {
    entry.names.iter().enumerate().filter_map(|(i, name)| Some(fit(asked, name)? - i32::from(i > 0))).max()
}

/// Whether an app goes by a name that is at least something like this one.
pub fn goes_by(app: &AppEntry, name: &str) -> bool {
    score(&Name::new(name), app).is_some_and(|score| score >= CLOSE)
}

/// How well an app is what someone means by `asked`.
fn score(asked: &Name, entry: &AppEntry) -> Option<i32> {
    // “VirtualBox” for “Oracle VirtualBox”, since VirtualBox.exe is what it starts.
    let by_file = entry.is_program(&asked.whole).then_some(SURE - 10);
    let best = best_fit(asked, entry).max(by_file)?;
    if !by_that_company(asked, entry) {
        return None;
    }
    // “Revo Uninstaller” is only for someone who says so. “Java Uninstaller” isn't Java.
    let removes = |name: &Name| name.words.iter().any(|w| w.starts_with("uninstall") || w.starts_with("avinstaller"));
    if removes(&entry.names[0]) && !removes(asked) {
        return None;
    }
    match entry.source {
        Source::Path => return (best >= 999).then_some(best - 300),
        Source::AppPaths if best < SURE => return None,
        _ => {}
    }
    let best = match comes_along(entry) {
        true if best < SURE && !asked.words.iter().any(|w| COMES_ALONG.contains(&w.as_str())) => return None,
        true => best - 250,
        false => best,
    };
    // The Start menu knows best how an app is started.
    let best = if entry.source == Source::StartMenu { best + 5 } else { best };
    (best > 0).then_some(best)
}

fn is_allowed_system_msc(exe: Option<&Path>) -> bool {
    let Some(path) = exe else { return false };
    let Some(name) = path.file_name().and_then(|n| n.to_str()).map(|s| s.to_ascii_lowercase()) else {
        return false;
    };
    if !matches!(name.as_str(), "devmgmt.msc" | "diskmgmt.msc") {
        return false;
    }
    let Some(sys_root) = std::env::var_os("SystemRoot") else {
        return false;
    };
    let sys32 = Path::new(&sys_root).join("System32");
    path.parent().is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(&sys32.to_string_lossy()))
}

fn entry_allowed(entry: &AppEntry, allow_all: bool) -> bool {
    use crate::commands::is_shell;
    let id = entry.id().unwrap_or_default().to_lowercase();
    let exe_name = entry.exe_name();
    let exe_is_shell = exe_name.as_deref().is_some_and(is_shell) && !is_allowed_system_msc(entry.exe.as_deref());
    allow_all
        || !(is_shell(&entry.name)
            || exe_is_shell
            // A desktop shortcut whose target couldn't be resolved could point at a shell or script.
            || (matches!(entry.target, AppTarget::Shortcut(_)) && entry.exe.is_none())
            // “Run”, where any command can be written, and the terminal in every language.
            || id == "microsoft.windows.shell.rundialog"
            || id.starts_with("microsoft.windowsterminal")
            || (entry.source == Source::Path && !entry.exe.as_deref().is_some_and(has_windows)))
}

/// Whether a program has windows of its own. Others are for a terminal and do what they
/// do at once: `logoff` asks nobody.
fn has_windows(exe: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    // Where the file tells about itself, and what it says there about its windows.
    let kind = || {
        let mut file = std::fs::File::open(exe).ok()?;
        let (mut at, mut head) = ([0; 4], [0; 94]);
        file.seek(SeekFrom::Start(0x3c)).ok()?;
        file.read_exact(&mut at).ok()?;
        file.seek(SeekFrom::Start(u32::from_le_bytes(at).into())).ok()?;
        file.read_exact(&mut head).ok()?;
        if !head.starts_with(b"PE\0\0") {
            return None;
        }
        let opt_size = u16::from_le_bytes([head[20], head[21]]);
        let magic = u16::from_le_bytes([head[24], head[25]]);
        if opt_size < 70 || !matches!(magic, 0x10b | 0x20b) {
            return None;
        }
        Some(u16::from_le_bytes([head[92], head[93]]))
    };
    const WITH_WINDOWS: u16 = 2;
    kind() == Some(WITH_WINDOWS)
}

#[derive(Debug, Clone, Default)]
pub struct AppIndex {
    pub entries: Vec<AppEntry>,
}

impl AppIndex {
    /// Everything that is like `query` and how much, the best first. Of two versions,
    /// the newest.
    fn ranked(&self, query: &str) -> Vec<(i32, &AppEntry)> {
        let asked = Name::new(query);
        let mut found: Vec<_> = self.entries.iter().filter_map(|e| Some((score(&asked, e)?, e))).collect();
        found.sort_by_cached_key(|(score, e)| {
            (Reverse(*score), e.source, e.names[0].words.len(), Reverse(e.names[0].numbers()))
        });
        found
    }

    #[cfg(test)]
    fn best(&self, query: &str) -> Option<(i32, &AppEntry)> {
        self.ranked(query).into_iter().next().filter(|(score, _)| *score >= CLOSE)
    }

    /// The best one that is still there, if it's no less than `least`. When the one that is meant has been
    /// removed, another that is only called something like it isn't that one.
    fn best_there(&self, query: &str, least: i32) -> Option<(i32, &AppEntry)> {
        let ranked = self.ranked(query);
        let was_here = ranked.iter().any(|(score, app)| *score >= SURE && app.is_gone());
        let least = if was_here { least.max(SURE) } else { least };
        ranked.into_iter().take_while(|(score, _)| *score >= least).find(|(_, app)| !app.is_gone())
    }

    /// What `find_app`, `app_for` and `suggest_apps` say, for a test with apps of its own.
    #[cfg(test)]
    pub fn find(&self, query: &str, allow_all: bool) -> Option<Found> {
        let (score, app) = self.best(query)?;
        entry_allowed(app, allow_all).then(|| Found::new(query, score, app.clone()).or(self, query, allow_all))
    }

    #[cfg(test)]
    pub fn find_for(&self, word: &str) -> Option<AppEntry> {
        self.ranked(word).into_iter().next().filter(|(score, _)| *score >= HAS_THE_WORDS).map(|(_, app)| app.clone())
    }

    #[cfg(test)]
    pub fn closest(&self, query: &str, allow_all: bool) -> Vec<String> {
        names_of(resembling(self, query, allow_all).into_iter(), 3)
    }

    #[cfg(windows)]
    pub fn build_windows() -> Self {
        let mut entries = Vec::new();
        // Both take a while, so they go side by side.
        let (apps, files) = std::thread::scope(|scope| {
            let files = scope.spawn(crate::shell::shortcut_names);
            (crate::shell::start_menu(), files.join().unwrap_or_default())
        });
        for (name, id, link) in apps {
            if !uninstalls(&name) {
                let mut entry = AppEntry::of_link(&name, AppTarget::StartMenu(id), link, Source::StartMenu);
                entry.also_called(&files);
                entries.push(entry);
            }
        }
        collect_shortcuts(entries.is_empty(), &mut entries);
        mark_shared(&mut entries);
        collect_windows_own(&mut entries);
        collect_app_paths(&mut entries);
        collect_uninstall_entries(&mut entries);
        collect_path_exes(&mut entries);
        Self { entries }
    }
}

const INDEX_TTL: Duration = Duration::from_secs(600);
/// A name that isn't in a list older than this is looked for in a new one.
/// The app may just have been installed.
const LOOK_AGAIN: Duration = Duration::from_secs(15);

fn index_cache() -> &'static RwLock<Option<(Instant, AppIndex)>> {
    static CACHE: OnceLock<RwLock<Option<(Instant, AppIndex)>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(None))
}

#[cfg(windows)]
pub fn warm_app_index() {
    let idx = AppIndex::build_windows();
    if let Ok(mut guard) = index_cache().write() {
        *guard = Some((Instant::now(), idx));
    }
}

/// Make a new list while the old one is still used. One at a time.
#[cfg(windows)]
fn renew_in_background() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static BUSY: AtomicBool = AtomicBool::new(false);
    struct Reset(&'static AtomicBool);
    impl Drop for Reset {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    if !BUSY.swap(true, Ordering::SeqCst) {
        std::thread::spawn(|| {
            let _reset = Reset(&BUSY);
            warm_app_index();
        });
    }
}

/// What to do with an answer from a list of this age.
#[derive(Debug, PartialEq, Eq)]
enum Trust {
    Yes,
    /// Use it, and make a new list for the next time.
    ButRenew,
    LookAgain,
}

/// What someone asks for may have been installed since the list was made, and then
/// something that is only like it is wrong. So a name that isn't right only counts in
/// a list that is new.
fn trust(age: Duration, best: Option<i32>) -> Trust {
    match best {
        Some(score) if score >= SURE && age < INDEX_TTL => Trust::Yes,
        Some(score) if score >= SURE => Trust::ButRenew,
        _ if age < LOOK_AGAIN => Trust::Yes,
        _ => Trust::LookAgain,
    }
}

/// Look for an app that fits no less than `least`, in a new list if the one there is
/// won't do.
#[cfg(windows)]
fn best_app(query: &str, least: i32) -> Option<(i32, AppEntry)> {
    // How old the list is, whether its best answer is gone from the PC, and the
    // best one that is there.
    let look = || {
        let cache = index_cache().read().ok()?;
        let (made, index) = cache.as_ref()?;
        let moved = index.ranked(query).first().is_some_and(|(score, app)| *score >= least && app.is_gone());
        Some((made.elapsed(), moved, index.best_there(query, least).map(|(score, e)| (score, e.clone()))))
    };
    if let Some((age, moved, best)) = look() {
        // An update may have put the app in another folder.
        let sure_of = best.as_ref().map(|(score, _)| *score).filter(|_| !moved);
        match trust(age, sure_of) {
            Trust::Yes => return best,
            Trust::ButRenew => {
                renew_in_background();
                return best;
            }
            Trust::LookAgain => {}
        }
    }
    warm_app_index();
    look()?.2
}

/// An app, and how it goes with the name someone gave.
#[derive(Debug, Clone)]
pub struct Found {
    pub app: AppEntry,
    /// Nobody can mean anything else by that name.
    pub sure: bool,
    /// It's called something else, which whoever asked has to know. “Notepad” and
    /// “Anteckningar” are the same, and so are “sportify” and “Spotify”.
    pub only_like: bool,
    /// Nothing here has the name that was given, and only a letter or two is wrong in it.
    pub nearly: bool,
    /// Others that go just as well by that name, such as last year's version.
    pub others: Vec<AppEntry>,
}

impl Found {
    fn new(query: &str, score: i32, app: AppEntry) -> Self {
        let asked = Name::new(query);
        let is_it = |name: &Name| fit(&asked, name).is_some_and(|fit| fit >= SURE) || is_misspelled(&asked, name);
        let nearly = score < SURE && app.names.iter().any(|name| wrong_letters(&asked, name).is_some());
        Self { sure: score >= SURE, only_like: !app.names.iter().any(is_it), nearly, app, others: Vec::new() }
    }

    fn or(self, index: &AppIndex, query: &str, allow_all: bool) -> Self {
        let as_sure = index.ranked(query).into_iter().take_while(|(score, _)| *score >= SURE).map(|(_, app)| app);
        let others = as_sure.filter(|app| app.target != self.app.target && entry_allowed(app, allow_all)).cloned().collect();
        Self { others, ..self }
    }
}

/// Surely the same name, with one letter wrong. In a short one, that may make it another
/// app's, and so does another number.
fn is_misspelled(asked: &Name, name: &Name) -> bool {
    let digits = |name: &Name| name.whole.chars().filter(char::is_ascii_digit).collect::<String>();
    asked.whole.chars().count() >= 7 && slips(&asked.whole, &name.whole) == Some(1) && digits(asked) == digits(name)
}

/// The app that someone means. When it's a shell, nothing that is only like it
/// is opened instead.
#[cfg(windows)]
pub fn find_app(query: &str, allow_all: bool) -> Option<Found> {
    let (score, app) = best_app(query, CLOSE)?;
    let found = entry_allowed(&app, allow_all).then(|| Found::new(query, score, app))?;
    let cache = index_cache().read().ok()?;
    Some(match cache.as_ref() {
        Some((_, index)) => found.or(index, query, allow_all),
        None => found,
    })
}

/// An app that says what it's for in its name, such as “Proton Mail” for “mail”.
#[cfg(windows)]
pub fn app_for(word: &str, allow_all: bool) -> Option<AppEntry> {
    best_app(word, HAS_THE_WORDS).map(|(_, app)| app).filter(|app| entry_allowed(app, allow_all))
}

/// Whether there is an app with this name, and not only something like it.
#[cfg(windows)]
pub fn surely_an_app(query: &str, allow_all: bool) -> bool {
    find_app(query, allow_all).is_some_and(|found| found.sure)
}

/// Whether someone means an app that needs Allow everything.
#[cfg(windows)]
pub fn needs_allow_everything(query: &str) -> bool {
    best_app(query, CLOSE).is_some_and(|(_, app)| !entry_allowed(&app, false))
}

/// Make the list, if there is none.
#[cfg(windows)]
fn have_a_list() {
    if index_cache().read().is_ok_and(|cache| cache.is_none()) {
        warm_app_index();
    }
}

/// The app with this program file.
#[cfg(windows)]
pub fn app_with_exe(exe: &str) -> Option<AppEntry> {
    have_a_list();
    let cache = index_cache().read().ok()?;
    let same = |e: &&AppEntry| e.exe.as_ref().is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(exe));
    cache.as_ref()?.1.entries.iter().find(same).cloned()
}

/// The app with this id.
#[cfg(windows)]
pub fn app_with_id(id: &str) -> Option<AppEntry> {
    have_a_list();
    let cache = index_cache().read().ok()?;
    cache.as_ref()?.1.entries.iter().find(|e| e.id().is_some_and(|it| it.eq_ignore_ascii_case(id))).cloned()
}

/// True when the Start menu has an app with this id. Never waits for the list of apps.
pub fn is_an_apps_id(id: &str) -> bool {
    index_cache().read().is_ok_and(|cache| {
        cache
            .as_ref()
            .is_some_and(|(_, index)| index.entries.iter().any(|e| e.id().is_some_and(|it| it.eq_ignore_ascii_case(id))))
    })
}

/// True when an app has exactly this name. Never waits for the list of apps.
pub fn is_installed(name: &str) -> bool {
    let asked = Name::new(name);
    index_cache().read().is_ok_and(|cache| {
        cache
            .as_ref()
            .is_some_and(|(_, index)| index.entries.iter().any(|e| e.names[0].whole == asked.whole))
    })
}

/// Names that are a little like `query`, for someone to choose from.
#[cfg(windows)]
pub fn suggest_apps(query: &str, allow_all: bool, limit: usize) -> Vec<String> {
    let Ok(cache) = index_cache().read() else {
        return Vec::new();
    };
    let Some((_, index)) = cache.as_ref() else {
        return Vec::new();
    };
    names_of(resembling(index, query, allow_all).into_iter().filter(|e| !e.is_gone()), limit)
}

fn names_of<'a>(apps: impl Iterator<Item = &'a AppEntry>, limit: usize) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for app in apps {
        if names.len() == limit {
            break;
        }
        if !names.contains(&app.name) {
            names.push(app.name.clone());
        }
    }
    names
}

/// The apps that are something like `query`, the closest first.
fn resembling<'a>(index: &'a AppIndex, query: &str, allow_all: bool) -> Vec<&'a AppEntry> {
    let asked = Name::new(query);
    let may_be = |e: &AppEntry| e.source <= Source::Desktop && entry_allowed(e, allow_all) && !comes_along(e);
    let ranked = index.ranked(query).into_iter().filter(|(score, _)| *score < CLOSE).map(|(_, e)| e);
    // After those that have something of the whole name, those with a word like one of its.
    let mut near: Vec<(usize, &AppEntry)> = index
        .entries
        .iter()
        .filter_map(|e| {
            let best = asked.telling.iter().filter(|w| w.chars().count() >= 3).filter_map(|word| {
                let (len, most) = (word.chars().count(), word.chars().count().max(3) / 4);
                let like = |w: &String| {
                    if w == word {
                        Some(0)
                    } else if len >= 4 && w.starts_with(word.as_str()) {
                        Some(1)
                    } else {
                        // Short words are too alike to say anything.
                        bounded_edit_distance(word, w, most).filter(|_| len >= 6).map(|d| d + 1)
                    }
                };
                e.names.iter().flat_map(|n| &n.telling).filter_map(like).min()
            });
            Some((best.min()?, e))
        })
        .collect();
    near.sort_by(|(a, x), (b, y)| (a, &x.name).cmp(&(b, &y.name)));
    ranked.chain(near.into_iter().map(|(_, e)| e)).filter(|e| may_be(e)).collect()
}

#[cfg(windows)]
pub fn cached_app_count() -> usize {
    index_cache()
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|(_, i)| i.entries.len()))
        .unwrap_or(0)
}

// ============================================================================
// Where the names come from, apart from the Start menu (see shell.rs)
// ============================================================================

/// Shortcuts on the desktop, and in the folders of the Start menu if Windows
/// wouldn't tell what is in it.
#[cfg(windows)]
fn collect_shortcuts(start_menu_too: bool, out: &mut Vec<AppEntry>) {
    use crate::shell::{known_folder, KnownFolder};
    let mut roots = vec![KnownFolder::Desktop, KnownFolder::PublicDesktop];
    if start_menu_too {
        roots.extend([KnownFolder::Programs, KnownFolder::CommonPrograms]);
    }
    for root in roots.into_iter().filter_map(known_folder) {
        walk_shortcut_dir(&root, 5, out);
    }
}

#[cfg(windows)]
fn walk_shortcut_dir(dir: &Path, depth: usize, out: &mut Vec<AppEntry>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            walk_shortcut_dir(&p, depth - 1, out);
            continue;
        }
        let is_shortcut = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["lnk", "url", "appref-ms"].iter().any(|kind| e.eq_ignore_ascii_case(kind)));
        let Some(name) = p.file_stem().and_then(|s| s.to_str()).filter(|n| is_shortcut && !uninstalls(n)) else {
            continue;
        };
        // The same app as in the Start menu. Looking up where it leads takes a while.
        let whole = Name::new(name).whole;
        if out.iter().any(|known| known.names[0].whole == whole) {
            continue;
        }
        let link = crate::shell::shortcut_target(&p);
        out.push(AppEntry::of_link(name, AppTarget::Shortcut(p.clone()), link, Source::Desktop));
    }
}

/// Find the shortcuts that tell a program what to do when another one leads to the same
/// program, such as the one to a certain profile in Chrome.
fn mark_shared(entries: &mut [AppEntry]) {
    use std::collections::{HashMap, HashSet};
    let program = |e: &AppEntry| e.exe.as_ref().map(|exe| exe.to_string_lossy().to_lowercase());
    let mut started_by: HashMap<String, HashSet<String>> = HashMap::new();
    for entry in entries.iter() {
        if let Some(program) = program(entry) {
            started_by.entry(program).or_default().insert(entry.names[0].whole.clone());
        }
    }
    for entry in entries.iter_mut().filter(|e| e.has_arguments) {
        let names = program(entry).and_then(|program| started_by.get(&program));
        entry.one_of_several = names.is_some_and(|names| names.len() > 1);
    }
}

/// What every Windows has, although the Start menu may leave it out, such as Device
/// Manager.
#[cfg(windows)]
fn collect_windows_own(out: &mut Vec<AppEntry>) {
    for (file, names) in ALSO_CALLED.iter().filter(|(key, _)| key.ends_with(".exe") || key.ends_with(".msc")) {
        if out.iter().any(|e| e.exe_name().as_deref() == Some(file)) {
            continue;
        }
        let Some(path) = crate::shell::windows_file(file) else { continue };
        // The Swedish name comes first.
        let name = if crate::system::windows_in_swedish() { names[0] } else { names.get(1).unwrap_or(&names[0]) };
        let mut letters = name.chars();
        let name: String = letters.next().into_iter().flat_map(char::to_uppercase).chain(letters).collect();
        out.push(AppEntry::new(&name, AppTarget::Exe(path), None, Source::AppPaths));
    }
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn enum_subkeys(root: windows_sys::Win32::System::Registry::HKEY, subkey: &str) -> Vec<String> {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, KEY_READ};
    let mut out = Vec::new();
    let wsub = to_wide(subkey);
    unsafe {
        let mut hkey = std::ptr::null_mut();
        if RegOpenKeyExW(root, wsub.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return out;
        }
        let mut idx = 0u32;
        let mut name = vec![0u16; 512];
        loop {
            let mut len = name.len() as u32;
            let rc = RegEnumKeyExW(
                hkey,
                idx,
                name.as_mut_ptr(),
                &mut len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if rc != 0 {
                break;
            }
            if len > 0 {
                out.push(String::from_utf16_lossy(&name[..len as usize]));
            }
            idx += 1;
        }
        RegCloseKey(hkey);
    }
    out
}

#[cfg(windows)]
fn read_reg_string(
    root: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    value_name: &str,
) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, KEY_READ, REG_EXPAND_SZ, REG_SZ,
    };
    let wsub = to_wide(subkey);
    let wval = to_wide(value_name);
    unsafe {
        let mut hkey = std::ptr::null_mut();
        if RegOpenKeyExW(root, wsub.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let mut ty = 0u32;
        let mut buf = vec![0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let rc = RegQueryValueExW(
            hkey,
            wval.as_ptr(),
            std::ptr::null_mut(),
            &mut ty,
            buf.as_mut_ptr() as *mut u8,
            &mut bytes,
        );
        RegCloseKey(hkey);
        if rc != 0 || bytes < 2 || !matches!(ty, REG_SZ | REG_EXPAND_SZ) {
            return None;
        }
        let units = (bytes as usize / 2).min(buf.len());
        let len = buf[..units].iter().position(|&c| c == 0).unwrap_or(units);
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// A program file that can be started as it is. Windows doesn't let anyone start
/// an app from the Store that way, and those are in the Start menu.
#[cfg(windows)]
fn startable(path: &Path) -> bool {
    path.is_file() && !path.to_string_lossy().to_lowercase().contains(r"\program files\windowsapps\")
}

#[cfg(windows)]
fn collect_app_paths(out: &mut Vec<AppEntry>) {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    const KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for sub in enum_subkeys(root, KEY) {
            let full = format!("{KEY}\\{sub}");
            let Some(raw) = read_reg_string(root, &full, "") else {
                continue;
            };
            let path = PathBuf::from(raw.trim_matches('"'));
            if startable(&path) {
                let name = sub.get(..sub.len().saturating_sub(4)).filter(|_| sub.to_lowercase().ends_with(".exe"));
                out.push(AppEntry::new(name.unwrap_or(&sub), AppTarget::Exe(path), None, Source::AppPaths));
            }
        }
    }
}

#[cfg(windows)]
fn parse_display_icon_exe(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    let no_idx = if let Some((left, _)) = trimmed.rsplit_once(',') {
        left.trim()
    } else {
        trimmed
    };
    let clean = no_idx.trim_matches('"');
    let p = PathBuf::from(clean);
    let is_exe = p
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !is_exe || !startable(&p) {
        return None;
    }
    let fname = p.file_name()?.to_string_lossy().to_lowercase();
    if fname.contains("unins") || fname == "msiexec.exe" || fname.contains("setup") {
        return None;
    }
    Some(p)
}

#[cfg(windows)]
fn collect_uninstall_entries(out: &mut Vec<AppEntry>) {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let roots = [
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
    ];
    for (root, base) in roots {
        for sub in enum_subkeys(root, base) {
            let key = format!("{base}\\{sub}");
            let Some(name) = read_reg_string(root, &key, "DisplayName") else {
                continue;
            };
            let lower = name.to_lowercase();
            if uninstalls(&lower) || lower.contains("redistributable") || lower.contains("runtime") {
                continue;
            }
            if let Some(icon) = read_reg_string(root, &key, "DisplayIcon") {
                if let Some(exe) = parse_display_icon_exe(&icon) {
                    out.push(AppEntry::new(&name, AppTarget::Exe(exe), None, Source::Uninstall));
                    continue;
                }
            }
            if let Some(loc) = read_reg_string(root, &key, "InstallLocation") {
                let dir = PathBuf::from(loc.trim_matches('"'));
                if dir.is_dir() {
                    let target_compact = norm_alnum(&lower);
                    if let Ok(rd) = std::fs::read_dir(&dir) {
                        for e in rd.flatten() {
                            let p = e.path();
                            if p.extension().is_some_and(|ex| ex.eq_ignore_ascii_case("exe")) && startable(&p) {
                                if let Some(st) = p.file_stem().and_then(|s| s.to_str()) {
                                    let sl = st.to_lowercase();
                                    let sc = norm_alnum(&sl);
                                    if !sl.contains("unins")
                                        && !sc.is_empty()
                                        && (target_compact.contains(&sc)
                                            || sc.contains(&target_compact))
                                    {
                                        out.push(AppEntry::new(&name, AppTarget::Exe(p), None, Source::Uninstall));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
fn collect_path_exes(out: &mut Vec<AppEntry>) {
    let Some(path_os) = std::env::var_os("PATH") else {
        return;
    };
    let mut seen_dirs = std::collections::HashSet::new();
    for dir in std::env::split_paths(&path_os) {
        let key = dir.to_string_lossy().to_lowercase();
        if !seen_dirs.insert(key) || !dir.is_dir() {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|ex| ex.eq_ignore_ascii_case("exe")) {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    out.push(AppEntry::new(stem, AppTarget::Exe(p.clone()), None, Source::Path));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(name: &str, id: &str, exe: &str) -> AppEntry {
        let exe = (!exe.is_empty()).then(|| PathBuf::from(exe));
        AppEntry::new(name, AppTarget::StartMenu(id.into()), exe, Source::StartMenu)
    }

    fn on_path(name: &str) -> AppEntry {
        let exe = PathBuf::from(format!(r"C:\Tools\{name}.exe"));
        AppEntry::new(name, AppTarget::Exe(exe), None, Source::Path)
    }

    /// The Start menu of a Windows in Swedish, with tools for a terminal on PATH.
    fn a_swedish_pc() -> AppIndex {
        let store = |name: &str, id: &str| start(name, &format!("{id}_8wekyb3d8bbwe!App"), "");
        AppIndex {
            entries: vec![
                start("Aktivitetshanteraren", "Microsoft.AutoGenerated.{1}", r"C:\Windows\system32\taskmgr.exe"),
                store("Anteckningar", "Microsoft.WindowsNotepad"),
                start("Audacity", r"{6D80}\Audacity\Audacity.exe", r"C:\Program Files\Audacity\Audacity.exe"),
                start("Audacity 4.0", r"{6D80}\Audacity 4\Audacity4.exe", r"C:\Program Files\Audacity 4\Audacity4.exe"),
                start("Battle.net", r"{7C5A}\Battle.net\Battle.net Launcher.exe", r"C:\Games\Battle.net Launcher.exe"),
                start("Brave", "Brave", r"C:\Program Files\Brave\brave.exe"),
                start("Claude", "Claude_pzs8sxrjxfjjc!Claude", ""),
                start("Developer Command Prompt", "Microsoft.AutoGenerated.{2}", r"C:\Windows\system32\cmd.exe"),
                store("Foton", "Microsoft.Windows.Photos"),
                start("Git FAQs", "https://gitforwindows.org/faq", "https://gitforwindows.org/faq"),
                start("Google Chrome", "Chrome", r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
                start("Google Drive", r"{6D80}\Google\GoogleDriveFS.exe", r"C:\Program Files\Google\GoogleDriveFS.exe"),
                store("Kalkylatorn med graffunktion", "Microsoft.WindowsCalculator"),
                store("Klocka", "Microsoft.WindowsAlarms"),
                start("Kommandotolken", r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\cmd.exe", r"C:\Windows\system32\cmd.exe"),
                start("Kör", "Microsoft.Windows.Shell.RunDialog", ""),
                store("Mediespelare", "Microsoft.ZuneMusic"),
                start("Notepad++", r"{6D80}\Notepad++\notepad++.exe", r"C:\Program Files\Notepad++\notepad++.exe"),
                start("OBS Studio", r"{6D80}\obs-studio\obs64.exe", r"C:\Program Files\obs-studio\obs64.exe"),
                start("Outlook (classic)", "Microsoft.Office.OUTLOOK.EXE.15", r"C:\Program Files\Office\OUTLOOK.EXE"),
                start("Python 3.12 (64-bit)", r"{6D80}\Python312\python.exe", r"C:\Python312\python.exe"),
                start("Python 3.14 (64-bit)", r"{6D80}\Python314\python.exe", r"C:\Python314\python.exe"),
                store("Skärmklippverktyget", "Microsoft.ScreenSketch"),
                start("Spotify", "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", ""),
                store("Telefonlänk", "Microsoft.YourPhone"),
                store("Terminal", "Microsoft.WindowsTerminal"),
                // The shell is meant, and not the program that only mentions it.
                start("Ubuntu", "Microsoft.AutoGenerated.{5}", r"C:\Program Files\WSL\wsl.exe"),
                start("Openbox Configuration Manager (Ubuntu)", "Microsoft.AutoGenerated.{6}", r"C:\Program Files\WSL\wslg.exe"),
                start("Visual Studio Code", "Microsoft.VisualStudioCode", r"C:\Programs\Code.exe"),
                start("VLC media player", r"{6D80}\VLC\vlc.exe", r"C:\Program Files\VLC\vlc.exe"),
                start("VLC media player - reset preferences and cache files", "Microsoft.AutoGenerated.{3}", r"C:\Program Files\VLC\vlc.exe"),
                store("Väder", "Microsoft.BingWeather"),
                start("Windows PowerShell", r"{1AC1}\powershell.exe", r"C:\Windows\system32\powershell.exe"),
                start("WinRAR", r"{6D80}\WinRAR\WinRAR.exe", r"C:\Program Files\WinRAR\WinRAR.exe"),
                start("WinRAR-hjälp", r"{6D80}\WinRAR\WinRAR.chm", r"C:\Program Files\WinRAR\WinRAR.chm"),
                start("World of Warcraft", "Microsoft.AutoGenerated.{4}", r"D:\WoW\World of Warcraft Launcher.exe"),
                on_path("antiword"),
                on_path("claude"),
                on_path("gpg-mail-tube"),
                on_path("node"),
                on_path("wowreg32"),
                start("Application Verifier (WOW)", r"{D652}\appverif.exe", r"C:\Windows\SysWOW64\appverif.exe"),
                start("Standard Notes", "org.standardnotes.standardnotes", r"C:\Programs\Standard Notes.exe"),
            ],
        }
    }

    #[test]
    fn an_app_is_found_by_what_people_call_it() {
        let pc = a_swedish_pc();
        for (said, meant) in [
            // What Windows calls it, and what it's called in the other language.
            ("Klocka", "Klocka"),
            ("klockan", "Klocka"),
            ("Clock", "Klocka"),
            ("Weather", "Väder"),
            ("vädret", "Väder"),
            ("Snipping Tool", "Skärmklippverktyget"),
            ("Phone Link", "Telefonlänk"),
            ("Photos", "Foton"),
            ("Task Manager", "Aktivitetshanteraren"),
            ("aktivitetshanterare", "Aktivitetshanteraren"),
            ("Kalkylatorn", "Kalkylatorn med graffunktion"),
            ("calculator", "Kalkylatorn med graffunktion"),
            ("mediaspelaren", "Mediespelare"),
            ("Anteckningar", "Anteckningar"),
            ("notepad", "Anteckningar"),
            // With or without the name of the company, and words that say nothing.
            ("Chrome", "Google Chrome"),
            ("Google Chrome", "Google Chrome"),
            ("Brave Browser", "Brave"),
            ("Microsoft Outlook", "Outlook (classic)"),
            ("Spotify-appen", "Spotify"),
            ("Spotify Music", "Spotify"),
            ("VLC Player", "VLC media player"),
            ("vlc", "VLC media player"),
            ("drive", "Google Drive"),
            ("Battle net", "Battle.net"),
            ("OBS", "OBS Studio"),
            ("WoW", "World of Warcraft"),
            ("VS Code", "Visual Studio Code"),
            // The app and not a tool with the same name.
            ("Claude", "Claude"),
            ("Notepad++", "Notepad++"),
            ("notepad plus plus", "Notepad++"),
            ("Standard Notes", "Standard Notes"),
            ("WinRAR", "WinRAR"),
            ("winrar-hjälp", "WinRAR-hjälp"),
            // Versions.
            ("Audacity", "Audacity"),
            ("Audacity 4", "Audacity 4.0"),
            ("Python", "Python 3.14 (64-bit)"),
            // Heard or written almost right.
            ("sportify", "Spotify"),
            ("Skärmklipverktyget", "Skärmklippverktyget"),
            ("audasity", "Audacity"),
            // Written together, or apart.
            ("Väderappen", "Väder"),
            ("obsstudio", "OBS Studio"),
            ("wordofwarcraft", "World of Warcraft"),
            ("Note pad", "Anteckningar"),
            // The whole name and a word more.
            ("Chrome Beta", "Google Chrome"),
            ("Python terminal", "Python 3.14 (64-bit)"),
            // A tool, when that is exactly what someone says.
            ("node", "node"),
        ] {
            let found = pc.best(said);
            assert_eq!(found.map(|(_, e)| e.name.as_str()), Some(meant), "{said}");
        }
        assert!(matches!(pc.best("claude").unwrap().1.target, AppTarget::StartMenu(_)));
    }

    #[test]
    fn something_else_is_never_opened_instead() {
        let pc = a_swedish_pc();
        for said in [
            // None of these is installed.
            "Word", "Gmail", "YouTube", "Photoshop", "Discord", "Steam", "Netflix", "Excel", "Teams", "Slack",
            // Not a name.
            "Google", "Microsoft", "appen", "", "  ", "x",
            // Two words more, and not even the whole name.
            "Chrome Remote Desktop", "World of Tanks",
            // Something that only comes along, unless someone says so.
            "Git",
        ] {
            let found = pc.best(said).map(|(_, e)| e.name.as_str());
            assert_eq!(found, None, "{said}");
        }
    }

    /// Every one of these has something in common with an app that is here, and none of
    /// them is that app. Its name is mentioned, but nothing is opened.
    #[test]
    fn a_name_that_is_only_a_little_like_an_app_opens_nothing() {
        let mut pc = a_swedish_pc();
        pc.entries.extend([
            start("Android Studio", r"{6D80}\Android Studio\bin\studio64.exe", r"C:\Program Files\Android Studio\bin\studio64.exe"),
            start("Green Office Grid", "Green.Office.Grid", r"C:\Program Files\Green Office\grid.exe"),
            start("Intel® Graphics Software", "AppUp.IntelArcSoftware_8j3eq9eme6ctt!INTELGRAPHICSSOFTWARE", ""),
            start("Microsoft Teams", "MSTeams_8wekyb3d8bbwe!MSTeams", ""),
            start("Registereditorn", r"{F38B}\regedit.exe", r"C:\Windows\regedit.exe"),
            start("Voice Access", r"{1AC1}\voiceaccess.exe", r"C:\Windows\system32\voiceaccess.exe"),
        ]);
        for (said, like) in [
            ("RStudio", Some("Android Studio")),
            ("GOG", Some("Green Office Grid")),
            ("Arc", Some("Intel® Graphics Software")),
            ("SketchUp", Some("Skärmklippverktyget")),
            ("Steam", Some("Microsoft Teams")),
            ("Access", Some("Voice Access")),
            ("Editor", Some("Registereditorn")),
            ("Preferences", Some("VLC media player - reset preferences and cache files")),
            ("Studio", Some("Android Studio")),
            ("Chat", None),
        ] {
            let found = pc.best(said).map(|(_, e)| e.name.as_str());
            assert_eq!(found, None, "{said}");
            let near = names_of(resembling(&pc, said, true).into_iter(), 3);
            assert_eq!(near.iter().find(|name| like == Some(name.as_str())).map(String::as_str), like, "{said}: {near:?}");
        }
    }

    /// Only these are opened while someone still talks, and without asking the AI.
    #[test]
    fn only_a_name_that_is_right_is_sure() {
        let mut pc = a_swedish_pc();
        pc.entries.extend([
            start("Utforskaren", "Microsoft.Windows.Explorer", ""),
            start("Install Additional Tools for Node.js", "Microsoft.AutoGenerated.{7}", r"C:\Windows\system32\cmd.exe"),
            start("PtUpdater", "Microsoft.AutoGenerated.{8}", r"C:\Program Files\Brother\PtUpdater.exe"),
            start("Teckenuppsättning", "Microsoft.AutoGenerated.{9}", r"C:\Windows\system32\charmap.exe"),
            on_path("file"),
            on_path("link"),
            on_path("grok"),
            start("Grok Bot", "Grok", r"C:\Programs\Grok\Grok.exe"),
            start("Verktyg för Windows", "Microsoft.Windows.AdministrativeTools", r"C:\Windows\system32\control.exe"),
        ]);
        let sure = |said: &str| pc.best(said).filter(|(score, _)| *score >= SURE).map(|(_, e)| e.name.as_str());
        for (said, meant) in [
            ("Klocka", "Klocka"),
            ("Chrome", "Google Chrome"),
            ("Google Chrome", "Google Chrome"),
            ("Microsoft Outlook", "Outlook (classic)"),
            ("notepad", "Anteckningar"),
            ("Spotify-appen", "Spotify"),
            ("drive", "Google Drive"),
            ("Windows PowerShell", "Windows PowerShell"),
        ] {
            assert_eq!(sure(said), Some(meant), "{said}");
        }
        for said in [
            // About something on the screen.
            "den", "det", "den här", "this", "that file", "the file", "the link", "it",
            // Part of a name, or somebody else's app.
            "map", "Windows Tools", "Windows Update", "Google Photos", "Visual Studio", "grok", "node", "verktyg",
        ] {
            assert_eq!(sure(said), None, "{said}");
        }
        assert_eq!(pc.best("Google Photos").map(|(_, e)| e.name.as_str()), None, "Microsoft's isn't Google's");
        assert_eq!(pc.best("grok").map(|(_, e)| e.name.as_str()), Some("Grok Bot"));
        assert_eq!(pc.best("Command Prompt").map(|(_, e)| e.name.as_str()), Some("Kommandotolken"));
    }

    #[test]
    fn an_app_goes_by_its_program_file_unless_others_do_too() {
        let mut pc = a_swedish_pc();
        pc.entries.push(start("Oracle VirtualBox", r"{6D80}\VirtualBox\VirtualBox.exe", r"C:\Program Files\VirtualBox\VirtualBox.exe"));
        let mut build = start("Grok Build", "Microsoft.AutoGenerated.{8}", r"C:\Programs\cursor\Cursor.exe");
        build.has_arguments = true;
        pc.entries.push(build);
        let found = pc.find("VirtualBox", false).unwrap();
        assert_eq!((found.app.name.as_str(), found.sure, found.only_like), ("Oracle VirtualBox", false, true));
        assert!(pc.find("Cursor", false).is_none(), "it's told what to do");
        // “Text editor” isn't an app called “text”.
        pc.entries.push(AppEntry::new("text", AppTarget::Exe(r"C:\Office\text.exe".into()), None, Source::AppPaths));
        assert!(pc.find("Text editor", false).is_none() && pc.find("text", false).is_some());
    }

    #[test]
    fn only_another_name_is_worth_telling() {
        let mut pc = a_swedish_pc();
        pc.entries.extend([start("Canvas", "Canvas", r"C:\Programs\Canvas.exe"), start("Telegram", "Telegram", r"C:\Programs\Telegram.exe")]);
        for same in [
            "Klocka", "klockan", "Clock", "Google Chrome", "chrome", "Battle net", "the Spotify app", "node", "winrar-hjälp",
            "sportify", "Skärmklipverktyget",
        ] {
            assert!(!pc.find(same, true).unwrap().only_like, "{same}");
        }
        for like in ["OBS", "VLC Player", "Chrome Beta", "WoW", "Audacity 5", "Canva", "Telegraph"] {
            assert!(pc.find(like, false).unwrap().only_like, "{like}");
        }
    }

    /// `logoff` asks nobody, and in `python` any command can be written.
    #[test]
    fn a_tool_for_a_terminal_needs_allow_everything() {
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        assert!(has_windows(&windows.join("explorer.exe")));
        for not in [windows.join(r"System32\ipconfig.exe"), windows.join("no-such-file.exe"), env!("CARGO_MANIFEST_DIR").into()] {
            assert!(!has_windows(&not), "{}", not.display());
        }
        let tool = |name: &str, file: &str| AppEntry::new(name, AppTarget::Exe(windows.join(file)), None, Source::Path);
        let pc = AppIndex { entries: vec![tool("ipconfig", r"System32\ipconfig.exe"), tool("explorer", "explorer.exe")] };
        assert!(pc.find("ipconfig", false).is_none() && pc.find("ipconfig", true).is_some());
        assert!(pc.find("explorer", false).is_some());
    }

    /// “Mail” and “music” say what an app is for.
    #[test]
    fn an_app_may_say_what_it_is_for() {
        let mut pc = a_swedish_pc();
        assert!(pc.find_for("mail").is_none(), "a tool for a terminal doesn't count");
        pc.entries.push(start("Mailbox", "Mailbox", r"C:\Programs\Mailbox.exe"));
        assert!(pc.find_for("mail").is_none(), "and neither does a part of a word");
        pc.entries.push(start("Proton Mail", "ProtonMail", r"C:\Programs\Proton Mail.exe"));
        pc.entries.push(start("Apple Music", "AppleMusic", r"C:\Programs\Apple Music.exe"));
        assert_eq!(pc.find_for("mail").map(|app| app.name), Some("Proton Mail".into()));
        assert_eq!(pc.find_for("music").map(|app| app.name), Some("Apple Music".into()));
        assert!(pc.find("mail", false).is_none(), "nobody says that it's called that");
    }

    #[test]
    fn shortcuts_to_the_same_program_are_told_apart() {
        let shortcut = |name: &str, exe: &str, has_arguments: bool| {
            let mut entry = start(name, name, exe);
            entry.has_arguments = has_arguments;
            entry
        };
        let mut entries = vec![
            shortcut("Wallet", r"C:\Wallet\wallet.exe", false),
            shortcut("Wallet Testnet", r"C:\WALLET\wallet.exe", true),
            // Its only one, although it has arguments.
            shortcut("Dropbox", r"C:\Dropbox\Dropbox.exe", true),
            shortcut("Dropbox", r"C:\Dropbox\Dropbox.exe", true),
        ];
        mark_shared(&mut entries);
        assert_eq!(entries.iter().map(|e| e.one_of_several).collect::<Vec<_>>(), [false, true, false, false]);
    }

    /// Reads the list of the PC it runs on, and starts nothing.
    #[test]
    fn windows_own_tools_are_in_the_list() {
        let pc = AppIndex::build_windows();
        for name in ["Enhetshanteraren", "Device Manager", "Diskhantering", "Disk Management", "Aktivitetshanteraren", "Task Manager"] {
            assert!(pc.find(name, false).is_some_and(|found| found.sure && !found.only_like), "{name}");
        }
    }

    #[test]
    fn a_shortcut_goes_by_its_file_name_too() {
        let mut entry = start("Resursövervakaren", "Microsoft.AutoGenerated.{1}", r"C:\Windows\system32\perfmon.exe");
        entry.also_called(&[("Resursövervakaren".into(), "Resource Monitor".into()), ("Väder".into(), "Weather".into())]);
        let pc = AppIndex { entries: vec![entry] };
        assert_eq!(pc.best("Resource Monitor").map(|(score, _)| score >= SURE), Some(true));
        assert!(pc.best("Weather").is_none());
    }

    #[test]
    fn an_app_whose_program_is_gone_is_passed_over() {
        let there = std::env::current_exe().unwrap();
        let old = start("Google Drive", r"{6D80}\Google\135.0.1.0\GoogleDriveFS.exe", r"C:\Glide test\135.0.1.0\GoogleDriveFS.exe");
        let new = start("Google Drive", r"{6D80}\Google\136.0.0.0\GoogleDriveFS.exe", there.to_str().unwrap());
        assert!(old.is_gone() && !new.is_gone());
        assert!(!start("Git FAQs", "https://gitforwindows.org/faq", "https://gitforwindows.org/faq").is_gone());
        assert!(!start("Spotify", "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", "").is_gone());
        let pc = AppIndex { entries: vec![old.clone(), new.clone()] };
        assert_eq!(pc.best_there("Google Drive", CLOSE).and_then(|(_, e)| e.id()), new.id());
        assert!(AppIndex { entries: vec![old] }.best_there("Google Drive", CLOSE).is_none());
        // Nobody who asks for that one means another that is only called almost the same.
        let (gone, like) = (start("Electron", "org.electron", r"C:\Glide test\electron.exe"), start("Electrum", r"{6D80}\Electrum\electrum.exe", there.to_str().unwrap()));
        let found = |entries: Vec<AppEntry>, name: &str| AppIndex { entries }.best_there(name, CLOSE).map(|(_, app)| app.name.clone());
        assert_eq!(found(vec![gone.clone(), like.clone()], "Electron"), None);
        assert_eq!(found(vec![gone, like.clone()], "Electrum"), Some("Electrum".into()));
        assert_eq!(found(vec![like], "Electron"), Some("Electrum".into()), "it may have been misheard");
    }

    #[test]
    fn shells_need_allow_everything_whatever_they_are_called() {
        let pc = a_swedish_pc();
        for said in [
            "powershell", "Windows PowerShell", "Kommandotolken", "Developer Command Prompt", "Kör", "Ubuntu",
            "terminal", "Windows Terminal",
        ] {
            let (_, found) = pc.best(said).unwrap();
            assert!(!entry_allowed(found, false) && entry_allowed(found, true), "{said}: {}", found.name);
        }
        assert!(!entry_allowed(&start("Terminál", "Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe!App", ""), false));
        assert!(entry_allowed(pc.best("Klocka").unwrap().1, false));
    }

    #[test]
    fn someone_gets_names_to_choose_from() {
        let pc = a_swedish_pc();
        let near = |said: &str, limit: usize| names_of(resembling(&pc, said, false).into_iter(), limit);
        for said in ["Google Kalender", "Word", "Photoshop", "Gmail", "Netflix"] {
            assert_eq!(near(said, 3), Vec::<String>::new(), "{said}");
        }
        assert_eq!(near("Python 4", 1), ["Python 3.12 (64-bit)"]);
        assert_eq!(near("Visual Basic", 3), ["Visual Studio Code"]);
        assert!(near("Windows PowerShell", 3).is_empty(), "never a shell");
    }

    #[test]
    fn an_old_list_only_counts_for_a_name_that_is_right() {
        let secs = Duration::from_secs;
        assert_eq!(trust(secs(5), Some(700)), Trust::Yes);
        assert_eq!(trust(secs(60), Some(1000)), Trust::Yes);
        assert_eq!(trust(secs(700), Some(1000)), Trust::ButRenew);
        // What was asked for may have been installed a moment ago.
        assert_eq!(trust(secs(60), Some(700)), Trust::LookAgain);
        // Paint may have been installed since the list with Paint 3D was made.
        assert_eq!(trust(secs(700), Some(900)), Trust::LookAgain);
        // So may something that isn't there at all.
        assert_eq!(trust(secs(60), None), Trust::LookAgain);
        assert_eq!(trust(secs(5), None), Trust::Yes);
    }

    /// These are programs that people install and ask for. What removes another program is
    /// left out of the list.
    #[test]
    fn a_program_that_is_called_uninstaller_is_in_the_list() {
        for removes in ["Uninstall VLC media player", "Avinstallera Spotify", "Audacity - Uninstall"] {
            assert!(uninstalls(removes), "{removes}");
        }
        for program in ["Revo Uninstaller", "IObit Uninstaller", "Bulk Crap Uninstaller"] {
            assert!(!uninstalls(program), "{program}");
        }
        // Someone who asks for a program never gets the one that removes it.
        let named = |name: &str| start(name, &format!("id {name}"), &format!(r"C:\{name}\a.exe"));
        let index = AppIndex { entries: ["BlueStacks Uninstaller", "Java Uninstaller", "Revo Uninstaller", "Notepad"].map(named).into() };
        for asked in ["BlueStacks", "Java"] {
            assert!(index.find(asked, true).is_none(), "{asked}");
        }
        assert!(index.find("revo uninstaller", true).is_some_and(|found| found.sure));
    }

    #[test]
    fn the_id_of_an_app_from_the_store_has_a_name_in_it() {
        assert_eq!(package_name("Microsoft.WindowsAlarms_8wekyb3d8bbwe!App").as_deref(), Some("Windows Alarms"));
        assert_eq!(package_name("WinDirStatTeam.WinDirStat_2386j6qhqh3n2!WinDirStat").as_deref(), Some("Win Dir Stat"));
        assert_eq!(package_name(r"{6D80}\7-Zip\7zFM.exe"), None);
    }

    #[test]
    fn bounded_edit_distance_catches_transposition() {
        assert_eq!(bounded_edit_distance("chrome", "chorme", 1), Some(1));
        assert_eq!(bounded_edit_distance("discord", "disocrd", 2), Some(1));
        assert_eq!(bounded_edit_distance("chrome", "notepad", 2), None);
    }

    #[test]
    fn entry_allowed_blocks_scripts_and_unresolved_shortcuts() {
        let mut bat = start("Backup", "Backup", r"C:\tools\backup.bat");
        bat.target = AppTarget::Shortcut(PathBuf::from(r"C:\Users\me\Desktop\backup.lnk"));
        assert!(!entry_allowed(&bat, false));
        assert!(entry_allowed(&bat, true));

        let mut unresolved = start("Mystery", "Mystery", "");
        unresolved.target = AppTarget::Shortcut(PathBuf::from(r"C:\Users\me\Desktop\mystery.lnk"));
        unresolved.exe = None;
        assert!(!entry_allowed(&unresolved, false));
        assert!(entry_allowed(&unresolved, true));
    }
}
