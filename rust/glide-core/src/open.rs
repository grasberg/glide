//! Opening things by name: what a name means, starting it, and finding the
//! window that comes up.
#![cfg(windows)]

use crate::app_index::{self, AppEntry, AppTarget, Found, Source};
use crate::approval::visible;
use crate::commands::{is_known_app, is_safe_app_name, is_shell, is_valid_unrestricted_app_name, map_app_name_pub};
use crate::lang::{t, Said};
use crate::said;
use crate::shell::{self, KnownFolder, Starting};
use crate::system::{self, WindowInfo};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What someone means by a name.
#[derive(Debug, Clone)]
pub enum Thing {
    /// One of their own folders, or another place that Explorer shows.
    Folder(PathBuf),
    App {
        app: Box<AppEntry>,
        /// It's called something else than what was asked for.
        only_like: bool,
        /// Others that go just as well by the name. One that is open comes first.
        others: Vec<AppEntry>,
    },
    /// A web page, as a full address.
    Web(String),
    /// Something that Windows finds a program for, such as `ms-settings:`. With
    /// Allow everything it can also be a path.
    Other(String),
    /// A program that is open, although Windows has no app with that name. It's only
    /// brought forward.
    Window(Box<WindowInfo>),
}

/// This PC, as far as opening something goes. The tests have one of their own.
trait Pc {
    fn app(&self, name: &str, allow_all: bool) -> Option<Found>;
    /// An app that says in its name what it's for.
    fn app_for(&self, word: &str, allow_all: bool) -> Option<AppEntry>;
    fn needs_allow_everything(&self, name: &str) -> bool;
    fn closest(&self, name: &str, allow_all: bool) -> Vec<String>;
    /// Whether a window belongs to some app that Windows knows of.
    fn is_an_apps(&self, window: &WindowInfo) -> bool;
    /// The app that Windows opens a kind of address or file with, such as the browser.
    fn usual_app(&self, kind: &str) -> Option<AppEntry>;
    /// The one in front first.
    fn windows(&self) -> Vec<WindowInfo>;
    /// Those on the person's other virtual desktops.
    fn windows_elsewhere(&self) -> Vec<WindowInfo>;
    fn front(&self) -> u64;
    fn start(&self, target: &AppTarget) -> Starting;
    fn open_with_windows(&self, what: &str) -> Starting;
    fn bring_forward(&self, hwnd: u64, stop: &dyn Fn() -> bool) -> bool;
    fn is_running(&self, process: u32) -> bool;
    /// Whether the person has clicked or pressed a key since the last time.
    fn pressed(&self) -> bool;
    /// Whether Windows is asking the person for permission.
    fn asks_permission(&self) -> bool;
    fn now(&self) -> Instant;
    fn rest(&self, time: Duration);
}

struct ThisPc {
    /// Glide's own process, whose windows don't count.
    glide: u32,
    presses: Cell<Option<(u64, u64)>>,
}

impl ThisPc {
    fn new(glide: u32) -> Self {
        Self { glide, presses: Cell::new(None) }
    }
}

impl Pc for ThisPc {
    fn app(&self, name: &str, allow_all: bool) -> Option<Found> {
        app_index::find_app(name, allow_all)
    }

    fn app_for(&self, word: &str, allow_all: bool) -> Option<AppEntry> {
        app_index::app_for(word, allow_all)
    }

    fn needs_allow_everything(&self, name: &str) -> bool {
        app_index::needs_allow_everything(name)
    }

    fn closest(&self, name: &str, allow_all: bool) -> Vec<String> {
        app_index::suggest_apps(name, allow_all, 3)
    }

    fn is_an_apps(&self, window: &WindowInfo) -> bool {
        app_index::app_with_exe(&window.path).is_some() || window.app_id().is_some_and(|id| app_index::is_an_apps_id(&id))
    }

    fn usual_app(&self, kind: &str) -> Option<AppEntry> {
        let (id, exe) = shell::default_app(kind);
        id.and_then(|id| app_index::app_with_id(&id)).or_else(|| {
            let exe = exe?;
            app_index::app_with_exe(&exe.to_string_lossy()).or_else(|| {
                let name = exe.file_stem()?.to_str()?.to_string();
                exe.is_file().then(|| AppEntry::new(&name, AppTarget::Exe(exe), None, Source::AppPaths))
            })
        })
    }

    fn windows(&self) -> Vec<WindowInfo> {
        system::list_windows(self.glide)
    }

    fn windows_elsewhere(&self) -> Vec<WindowInfo> {
        system::list_windows_elsewhere(self.glide)
    }

    fn front(&self) -> u64 {
        system::active_window()
    }

    fn start(&self, target: &AppTarget) -> Starting {
        shell::start(target)
    }

    fn open_with_windows(&self, what: &str) -> Starting {
        shell::open_with_windows(what)
    }

    fn bring_forward(&self, hwnd: u64, stop: &dyn Fn() -> bool) -> bool {
        system::bring_forward(hwnd, stop)
    }

    fn is_running(&self, process: u32) -> bool {
        shell::is_running(process)
    }

    fn pressed(&self) -> bool {
        // One that has been held down all the time isn't new, such as the shortcut.
        let now = (system::clicks_count(), system::strokes_count());
        self.presses.replace(Some(now)).is_some_and(|before| before != now)
    }

    fn asks_permission(&self) -> bool {
        system::is_asking_permission()
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn rest(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// How ordinary websites end. A file can end in almost anything else, such as
/// `readme.md` or `budget.csv`, and its name must not leave the PC as an address.
const SITES: &[&str] = &[
    "se", "nu", "com", "org", "net", "info", "biz", "edu", "gov", "eu", "io", "dev", "app", "ai", "tv", "me", "co", "gg", "cc", "fm",
    "shop", "store", "online", "site", "website", "blog", "cloud", "xyz", "tech", "news", "live", "games", "social", "studio",
    "page", "link", "club", "world", "space", "today", "digital", "agency", "media", "network", "design", "email", "chat", "zone",
    "group", "team", "academy", "works", "travel",
    "no", "dk", "fi", "is", "ax", "de", "uk", "ie", "us", "ca", "fr", "es", "pt", "it", "nl", "be", "at", "ch", "pl", "ee", "lv",
    "lt", "cz", "hu", "gr", "ro", "ua", "tr", "au", "nz", "jp", "kr", "cn", "in", "br", "mx", "za", "il",
];

/// The full address, when `text` is one of an ordinary web page, such as
/// `svt.se/nyheter`. Never a file, a program or an address with a password in it.
pub fn web_address(text: &str) -> Option<String> {
    let text = text.trim();
    let lower = text.to_lowercase();
    let scheme = ["https://", "http://"].iter().find(|s| lower.starts_with(**s)).map_or(0, |s| s.len());
    let rest = text.get(scheme..)?;
    let (host, page) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let host = host.to_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    let (last, others) = labels.split_last()?;
    let plain = |label: &&str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_alphanumeric() || c == '-')
    };
    let surely_a_site = scheme > 0 || (others.len() > 1 && others[0] == "www" && !matches!(
        *last,
        "csv" | "exe" | "bat" | "cmd" | "ps1" | "vbs" | "dll" | "msi" | "zip" | "7z" | "rar"
            | "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "txt"
            | "json" | "xml" | "yaml" | "yml" | "toml" | "html" | "htm" | "css" | "js" | "ts"
            | "rs" | "py" | "sh" | "iso" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg"
            | "mp3" | "mp4" | "wav" | "mov" | "avi" | "mkv"
    ));
    let ends_well = match surely_a_site {
        true => last.chars().count() >= 2 && last.chars().all(char::is_alphabetic),
        false => SITES.contains(last),
    };
    let has_mixed_script = labels.iter().any(|label| {
        let has_ascii = label.chars().any(|c| c.is_ascii_alphabetic());
        let has_confusable = label.chars().any(|c| {
            ('\u{0400}'..='\u{04FF}').contains(&c) || ('\u{0370}'..='\u{03FF}').contains(&c)
        });
        has_ascii && has_confusable
    });
    if others.is_empty() || !others.iter().all(plain) || !ends_well || has_mixed_script {
        return None;
    }
    // What someone searches for often has these in it, such as “don't stop me now”.
    let page = page.replace(' ', "%20").replace('\'', "%27").replace('"', "%22");
    let address = format!("https://{host}{page}");
    url::Url::parse(&address).ok()?;
    system::is_safe_https_url(&address).then_some(address)
}

/// One of the person's own folders. `None` for something else.
fn folder(name: &str) -> Option<Result<Thing, Said>> {
    let which = match name {
        "desktop" => KnownFolder::Desktop,
        "downloads" => KnownFolder::Downloads,
        "documents" => KnownFolder::Documents,
        "pictures" => KnownFolder::Pictures,
        "videos" => KnownFolder::Videos,
        "music folder" => KnownFolder::Music,
        "recycle bin" => return Some(Ok(Thing::Folder("shell:RecycleBinFolder".into()))),
        _ => return None,
    };
    let there = shell::known_folder(which).map(Thing::Folder);
    Some(there.ok_or_else(|| said!("Windows doesn’t say where that folder is.", "Windows säger inte var mappen finns.")))
}

/// A whole path, or an address that some program has, such as `ms-settings:display`.
/// `None` for something else.
fn place(pc: &dyn Pc, name: &str) -> Option<Result<Thing, Said>> {
    let scheme = name.split_once(':').map_or("", |(scheme, _)| scheme);
    let on_a_disk = scheme.len() == 1 && scheme.chars().all(|c| c.is_ascii_alphabetic());
    if on_a_disk {
        // Reject drive-relative paths like "C:foo.exe"; require "C:\..." or "C:/...".
        if !matches!(name.as_bytes().get(2), Some(b'\\' | b'/')) {
            return None;
        }
        if Path::new(name).exists() {
            return Some(Ok(Thing::Other(name.to_string())));
        }
        let name = visible(name);
        return Some(Err(said!(
            "“{name}” isn’t there. Check the path, or search for the file with Windows+S.",
            "”{name}” finns inte. Kontrollera sökvägen, eller sök efter filen med Windows+S."
        )));
    }
    // Do not call `exists()` on UNC paths (`\\server\share`), which triggers outbound SMB/NTLM auth.
    if name.starts_with(r"\\") {
        let name = visible(name);
        return Some(Err(said!(
            "Glide won’t open network paths (“{name}”) automatically.",
            "Glide öppnar inte nätverkssökvägar (”{name}”) automatiskt."
        )));
    }
    if scheme.eq_ignore_ascii_case("shell") {
        return Some(Ok(Thing::Folder(name.into())));
    }
    let plain = scheme.len() > 1
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && !scheme.contains("..")
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    (plain && pc.usual_app(scheme).is_some()).then(|| Ok(Thing::Other(name.to_string())))
}

/// What Windows opens an address or a file with, by its beginning or its ending.
fn opens_with(pc: &dyn Pc, address: &str) -> Option<AppEntry> {
    let kind = match address.split_once(':') {
        // One letter is a disk.
        Some((scheme, _)) if scheme.chars().count() > 1 => scheme.to_string(),
        _ => match Path::new(address).extension()?.to_str()? {
            // A link to a page.
            ends if ends.eq_ignore_ascii_case("url") => "https".to_string(),
            ends => format!(".{ends}"),
        },
    };
    pc.usual_app(&kind)
}

/// Whether a file is a program or one of Windows' own consoles, and not something
/// that a program shows.
fn is_program(file: &str) -> bool {
    let ends = file.rsplit_once('.').map(|(_, ends)| ends.to_ascii_lowercase());
    matches!(ends.as_deref(), Some("exe" | "msc" | "cpl"))
}

/// A program that comes with Windows.
fn windows_program(file: &str) -> Option<AppEntry> {
    let path = shell::windows_file(file)?;
    let name = file.trim_end_matches(".exe").to_string();
    Some(AppEntry::new(&name, AppTarget::Exe(path), None, Source::AppPaths))
}

/// The window that goes by a name no app has. It may belong to a program that is only
/// a file in some folder, or one that someone is building.
fn window_called(pc: &dyn Pc, name: &str, windows: Vec<WindowInfo>, allow_all: bool) -> Option<WindowInfo> {
    let name = app_index::without_filler(name)?;
    let whole = app_index::norm_alnum(&name);
    if whole.chars().count() < 3 {
        return None;
    }
    // The title of an app says what is in it: a page, a document or, in Explorer, a folder.
    let shows_its_name = |w: &WindowInfo| match w.exe_name.to_lowercase().as_str() {
        "explorer.exe" => false,
        exe => shows_others(exe) || !pc.is_an_apps(w),
    };
    let by_program = windows.iter().position(|w| program_name(w) == whole);
    let found = by_program.or_else(|| windows.iter().position(|w| title_names_app(w, &name) && shows_its_name(w)))?;
    // What is typed next goes there.
    windows.into_iter().nth(found).filter(|w| allow_all || !is_shell(&w.exe_name))
}

/// Find out what `name` means here. Starts nothing.
pub fn what_is(name: &str, allow_all: bool) -> Result<Thing, Said> {
    meant(&ThisPc::new(std::process::id()), name, allow_all)
}

fn meant(pc: &dyn Pc, name: &str, allow_all: bool) -> Result<Thing, Said> {
    let name = name.trim();
    let usual = map_app_name_pub(name);
    if let Some(folder) = folder(&usual) {
        return folder;
    }
    let app = |name: &str| pc.app(name, allow_all);
    if let Some(address) = web_address(name).filter(|_| !app(name).is_some_and(|found| found.sure)) {
        return Ok(Thing::Web(address));
    }
    // Windows only gets text from outside when someone has allowed everything, and
    // then only a whole path or an address that some program has.
    let place = || place(pc, name);
    if let Some(place) = (allow_all && is_valid_unrestricted_app_name(name)).then(place).flatten() {
        return place;
    }
    if name.contains("://") {
        let name = visible(name);
        return Err(said!("Windows has nothing that can open “{name}”.", "Windows har inget som kan öppna ”{name}”."));
    }
    // Someone who asks for the browser knows that it's called something else.
    let known = |app: Option<AppEntry>| app.map(|app| Thing::App { app: Box::new(app), only_like: false, others: Vec::new() });
    let any_of = |names: &[&str]| names.iter().find_map(|name| app(name).filter(|found| found.sure)).map(|found| found.app);
    let app_for = |word: &str| pc.app_for(word, allow_all);
    // Windows' own address for it, when there is an app that has it.
    let address = |address: &str| opens_with(pc, address).map(|_| Thing::Other(address.to_string()));
    let named = |name: &str| app(name).map(|found| Thing::App { app: Box::new(found.app), only_like: found.only_like, others: found.others });
    let found = match usual.as_str() {
        "files" => known(any_of(&["file explorer"]).or_else(|| windows_program("explorer.exe"))),
        "browser" => known(pc.usual_app("https")).or_else(|| Some(Thing::Web("https://www.google.com".into()))),
        "mail" => known(
            pc.usual_app("mailto").or_else(|| any_of(&["outlook", "thunderbird", "proton mail"])).or_else(|| app_for("mail")),
        ),
        "calendar" => known(
            app_for("calendar").or_else(|| app_for("kalender")).or_else(|| any_of(&["outlook", "thunderbird"])),
        ),
        "music" => known(any_of(&["spotify"]).or_else(|| app_for("music")).or_else(|| any_of(&["media player"]))),
        "camera" => known(any_of(&["camera"])).or_else(|| address("microsoft.windows.camera:")),
        "settings" => known(any_of(&["settings"])).or_else(|| address("ms-settings:")),
        "calculator" => known(any_of(&["calculator"]).or_else(|| windows_program("calc.exe"))),
        "notes" | "notepad" | "textedit" => known(any_of(&["notepad"]).or_else(|| windows_program("notepad.exe"))),
        "task manager" | "aktivitetshanteraren" => known(any_of(&["task manager"]).or_else(|| windows_program("Taskmgr.exe"))),
        _ => named(&usual).or_else(|| named(name)),
    };
    if let Some(thing) = found {
        return Ok(thing);
    }
    if !allow_all && [usual.as_str(), name].into_iter().any(|name| pc.needs_allow_everything(name)) {
        let name = visible(name);
        return Err(said!(
            "“{name}” can change anything on this PC, so Glide only opens it with Allow everything on, in Settings → Ask before.",
            "”{name}” kan ändra vad som helst på datorn. Glide öppnar det bara när Tillåt allt är på, i Inställningar → Fråga först."
        ));
    }
    // One of Windows' own by the name of its file, such as `ncpa.cpl`.
    let only_a_file = is_program(name) && !name.contains(['\\', '/', ':']);
    if let Some(app) = (allow_all && only_a_file).then_some(name).and_then(windows_program) {
        return Ok(Thing::App { app: Box::new(app), only_like: false, others: Vec::new() });
    }
    let window = |windows: Vec<WindowInfo>| window_called(pc, &usual, windows, allow_all);
    if let Some(window) = window(pc.windows()).or_else(|| window(pc.windows_elsewhere())) {
        return Ok(Thing::Window(Box::new(window)));
    }
    if matches!(usual.as_str(), "mail" | "calendar" | "music") {
        let name = visible(name);
        return Err(said!(
            "Windows has no app chosen for “{name}”. Say which app or website you mean.",
            "Windows har ingen app vald för ”{name}”. Säg vilken app eller webbplats du menar."
        ));
    }
    Err(no_such_app(pc, name, allow_all))
}

/// What to say about a name that means nothing here, and what may help.
fn no_such_app(pc: &dyn Pc, name: &str, allow_all: bool) -> Said {
    let shown = visible(name);
    let mut why = said!("There’s no app called “{shown}” on this PC.", "Det finns inget program som heter ”{shown}” på den här datorn.");
    let closest = pc.closest(name, allow_all).join(", ");
    if !closest.is_empty() {
        why = why.and(said!("The closest: {closest}.", "Närmast: {closest}."));
    }
    // What looks like an address or a file may be one. The first is a guess, but
    // Windows knows a program for most kinds of files.
    let is_a_file = opens_with(pc, name).is_some() || name.contains('\\');
    let has_a_port = name.split_once(':').is_some_and(|(_, port)| !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()));
    if !is_a_file && !name.contains(char::is_whitespace) && (name.contains(['.', '/']) || has_a_port) {
        why = why.and(said!(
            "If it’s a web address, write it with https:// in front.",
            "Om det är en webbadress: skriv den med https:// först."
        ));
    }
    let ends = Path::new(name).extension().and_then(|ends| ends.to_str()).unwrap_or_default();
    if is_a_file || ((2..=5).contains(&ends.len()) && ends.chars().all(char::is_alphanumeric)) {
        why = why.and(match allow_all {
            true => said!(
                "If it’s a file, give its whole path, or search for it with Windows+S.",
                "Om det är en fil: skriv hela sökvägen, eller sök efter den med Windows+S."
            ),
            false => said!("If it’s a file, search for it with Windows+S.", "Om det är en fil: sök efter den med Windows+S."),
        });
    }
    why
}

/// Is this surely something Glide can open? A name that is only like an app's
/// may be misheard, or be about something on the screen.
pub fn surely_opens(name: &str, allow_all: bool) -> bool {
    let usual = map_app_name_pub(name);
    if is_known_app(&usual) {
        return what_is(name, allow_all).is_ok_and(|thing| !matches!(thing, Thing::App { only_like: true, .. } | Thing::Window(_)));
    }
    app_index::surely_an_app(&usual, allow_all)
        || (is_safe_app_name(name) && app_index::surely_an_app(name, allow_all))
        || web_address(name).is_some()
}

/// The app that someone most likely asked for, when only a letter or two is wrong in its name and an
/// AI wants to open something else. Google once heard “ljudspelaren” for “Ljudinspelaren”, and the
/// AI opened Spotify. Someone who names an app that is here isn't misheard: the AI may well open
/// svt.se for “öppna Chrome och gå till SVT”.
pub fn meant_another(asked: &str, wants: &str, allow_all: bool) -> Option<String> {
    another(&ThisPc::new(std::process::id()), asked, wants, allow_all)
}

fn another(pc: &dyn Pc, asked: &str, wants: &str, allow_all: bool) -> Option<String> {
    // “Mejlen” and “bilderna” are what people call many things.
    if is_known_app(&map_app_name_pub(asked)) {
        return None;
    }
    let theirs = pc.app(asked, allow_all).filter(|found| found.nearly)?.app;
    let is_it = match meant(pc, wants, allow_all) {
        // The AI has heard it, too. When what it wants is also called almost that, it knows best.
        Ok(Thing::App { app, others, .. }) => {
            others.iter().chain([&*app]).any(|app| app.target == theirs.target || app_index::goes_by(app, asked))
        }
        // The app may have a page on the web.
        _ => {
            let page = app_index::norm_alnum(wants);
            [asked, theirs.name.as_str()].iter().any(|name| page.contains(&app_index::norm_alnum(name)))
        }
    };
    (!is_it).then_some(theirs.name)
}

/// Programs that show windows for others, so their name doesn't tell whose a
/// window is.
fn shows_others(exe: &str) -> bool {
    matches!(
        exe,
        "applicationframehost.exe" | "explorer.exe" | "mmc.exe" | "cmd.exe" | "powershell.exe" | "pwsh.exe"
            | "windowsterminal.exe" | "conhost.exe" | "openconsole.exe" | "java.exe" | "javaw.exe" | "python.exe"
            | "pythonw.exe" | "wsl.exe" | "wslg.exe" | "msrdc.exe" | "rundll32.exe" | "dllhost.exe" | "electron.exe"
            | "steam.exe"
    )
}

/// A folder that belongs to one app, and not one that many share.
fn own_folder(exe: &Path) -> Option<String> {
    let folder = exe.parent()?.to_str()?.to_lowercase();
    let shared = ["\\windows", "\\system32", "\\syswow64", "\\program files", "\\program files (x86)", "\\programs", "\\bin", "\\desktop", "\\downloads"];
    (folder.matches('\\').count() >= 2 && !shared.iter().any(|end| folder.ends_with(end))).then(|| folder + "\\")
}

/// A browser that a tool controls has windows of its own, with another profile in
/// another folder. The person's own profiles say `UserData`.
fn another_profile(its: &str, id: &str) -> bool {
    let (its, id) = (its.to_lowercase(), id.to_lowercase());
    its.strip_prefix(&id).and_then(|rest| rest.strip_prefix('.')).is_some_and(|rest| !rest.starts_with("userdata"))
}

/// Whether an address is one that a store starts a game with. Others lead to a place in an
/// app, such as a vault in Obsidian.
fn is_a_game(address: &str) -> bool {
    const STORES: [&str; 14] = [
        "steam", "com.epicgames.launcher", "uplay", "origin", "origin2", "link2ea", "battlenet", "goggalaxy", "amazon-games", "riotclient",
        "roblox", "itch", "heroic", "playnite",
    ];
    address.split_once("://").is_some_and(|(scheme, _)| STORES.iter().any(|store| scheme.eq_ignore_ascii_case(store)))
}

/// True when `window` is one of the app's own.
pub fn belongs(window: &WindowInfo, app: &AppEntry) -> bool {
    if let (Some(its), Some(id)) = (window.app_id(), app.id()) {
        if its.eq_ignore_ascii_case(id) {
            return true;
        }
        // Some other app in the Start menu, although it may be shown by the same
        // program, such as a web page that has been installed as an app.
        if its.contains("_crx_") || app_index::is_an_apps_id(&its) || another_profile(&its, id) {
            return false;
        }
    }
    let Some(exe) = &app.exe else {
        // From the Store: then the id tells. Otherwise only the names are left.
        return !app.id().is_some_and(|id| id.contains('!')) && named_as(window, app);
    };
    let program = window.exe_name.to_lowercase();
    // A game from a store. A folder, a song or a chat may well have the same name in it.
    if is_a_game(&exe.to_string_lossy()) {
        return !shows_others(&program) && app_index::norm_alnum(&window.title) == app_index::norm_alnum(&app.name);
    }
    // Windows' own consoles are files, and the same program shows them all.
    if exe.extension().is_some_and(|ends| ends.eq_ignore_ascii_case("msc")) {
        return program == "mmc.exe" && app.called().any(|name| title_names_app(window, &name));
    }
    let path = window.path.to_lowercase();
    if path == exe.to_string_lossy().to_lowercase() {
        return !(shows_others(&program) || app.one_of_several) || title_names_app(window, &app.name);
    }
    // A launcher or an updater, which starts another program beside it.
    own_folder(exe).is_some_and(|folder| path.starts_with(&folder)) && named_as(window, app)
}

/// The name of a window's program, letters and digits only.
fn program_name(window: &WindowInfo) -> String {
    let file = window.exe_name.to_lowercase();
    app_index::norm_alnum(file.strip_suffix(".exe").unwrap_or(&file))
}

/// The window's program or title has the app's name.
fn named_as(window: &WindowInfo, app: &AppEntry) -> bool {
    let name = app_index::norm_alnum(&app.name);
    (name.chars().count() >= 3 && program_name(window) == name) || title_names_app(window, &app.name)
}

/// True when the title has the app's name as whole words. A browser shows the
/// title of a page and an editor the name of a file, which can be anything.
fn title_names_app(window: &WindowInfo, name: &str) -> bool {
    let exe = window.exe_name.to_lowercase();
    if matches!(
        exe.strip_suffix(".exe").unwrap_or(&exe),
        "chrome" | "msedge" | "firefox" | "brave" | "opera" | "vivaldi" | "arc" | "code" | "cursor" | "notepad" | "notepad++"
    ) {
        return false;
    }
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    };
    let (title, name) = (words(&window.title), words(name));
    name.concat().chars().count() >= 3 && title.windows(name.len()).any(|part| part == name)
}

/// What came of opening something.
#[derive(Debug)]
pub struct Opened {
    /// Where to go on. `None` when no window came up in time, or before `stop`.
    pub window: Option<WindowInfo>,
    pub was_open: bool,
    /// Whether it's in front. Windows sometimes keeps another window there.
    pub in_front: bool,
    /// What it's called, when that isn't what was asked for: “OBS Studio” for “OBS”.
    /// `None` when it's the same in another language or spelling.
    pub name: Option<String>,
    /// Only a small first window has come up, such as a splash screen.
    pub unfinished: bool,
}

/// How long to wait for a window. Something that only sits beside the clock
/// never shows one.
const FOR_A_WINDOW: Duration = Duration::from_secs(12);
/// And how long when a small first one, such as a splash screen, is up already.
const FOR_THE_NEXT: Duration = Duration::from_secs(30);
/// How long a window that nobody knows has to stay in front to count.
const STAYS: Duration = Duration::from_millis(350);
/// Someone who pressed a key so lately may be in the middle of a word.
const STILL_WRITES: Duration = Duration::from_millis(1200);
/// And one that was open already but has nothing to do with the app.
const HANDED_OVER: Duration = Duration::from_millis(1000);

/// How long an old window may take to show the page or the folder. After that, it
/// is taken for granted.
const IN_AN_OLD_ONE: Duration = Duration::from_millis(2500);

/// What has been started and hasn't shown a window yet, for as long as `NOT_AGAIN`.
/// Whoever asks for the same thing meanwhile only goes on waiting for it.
static STARTED: Mutex<Vec<Waiting>> = Mutex::new(Vec::new());
const NOT_AGAIN: Duration = Duration::from_secs(30);

/// Bring the thing forward, or start it and wait for its window. Blocks. `stop`
/// is asked all the time, and `say` tells the person when it takes long. While they are
/// `busy` writing to Glide, nothing comes forward. An error means that nothing was started.
pub fn open(thing: &Thing, self_pid: u32, stop: &dyn Fn() -> bool, busy: &dyn Fn() -> bool, say: &dyn Fn(&str)) -> Result<Opened, Said> {
    open_on(&ThisPc::new(self_pid), &STARTED, thing, stop, busy, say)
}

fn open_on(
    pc: &dyn Pc,
    started: &Mutex<Vec<Waiting>>,
    thing: &Thing,
    stop: &dyn Fn() -> bool,
    busy: &dyn Fn() -> bool,
    say: &dyn Fn(&str),
) -> Result<Opened, Said> {
    let name = match thing {
        Thing::App { app, only_like: true, .. } => Some(app.name.clone()),
        _ => None,
    };
    let was_open = |window: WindowInfo| {
        // Whoever asked has to hear that it's another one with that name.
        let others = match thing {
            Thing::App { app, others, .. } if !belongs(&window, app) => others.as_slice(),
            _ => &[],
        };
        let other = others.iter().find(|app| belongs(&window, app)).map(|app| app.name.clone());
        let in_front = bring_forward(pc, &window, goes_on_writing(pc, stop), stop, busy);
        Ok(Opened { window: Some(where_it_is(window)), was_open: true, in_front, name: other.or(name.clone()), unfinished: false })
    };
    let begun = {
        let mut started = started.lock().unwrap_or_else(|e| e.into_inner());
        started.retain(|wait| pc.now() - wait.asked < NOT_AGAIN);
        started.iter().position(|wait| same(&wait.thing, thing)).map(|i| started.swap_remove(i))
    };
    let mut wait = match begun {
        Some(mut wait) => {
            // What has come up since then may be another app's. One that Windows doesn't know may
            // still be its own, such as a sign-in.
            // So may one of the same program, when that shows several, such as the profiles of
            // a browser.
            let same_program = |w: &WindowInfo, app: &AppEntry| app.exe.as_deref().is_some_and(|exe| w.path.eq_ignore_ascii_case(&exe.to_string_lossy()));
            let its = |w: &WindowInfo| {
                let named = |app: &AppEntry| belongs(w, app) || title_names_app(w, &app.name) || same_program(w, app);
                wait.process == Some(w.pid) || wait.app.as_ref().is_none_or(named)
            };
            let others: Vec<WindowInfo> = pc.windows().into_iter().filter(|w| !its(w) && pc.is_an_apps(w)).collect();
            wait.before.extend(others);
            Waiting { first: None, front: None, front_before: pc.front(), ..wait }
        }
        None => {
            let before = pc.windows();
            let (app, host) = shown_by(pc, thing);
            let others = match thing {
                Thing::App { others, .. } => others.as_slice(),
                _ => &[],
            };
            if let Some(app) = &app {
                // The one that was used last comes first, after those that stay on top
                // whichever is used.
                let its = |windows: Vec<WindowInfo>| {
                    let its = |w: &WindowInfo| belongs(w, app) || others.iter().any(|app| belongs(w, app));
                    windows.into_iter().filter(its).min_by_key(|w| w.on_top)
                };
                if let Some(window) = its(before.clone()).or_else(|| its(pc.windows_elsewhere())) {
                    return was_open(window);
                }
            }
            if stop() {
                return Err(said!("Stopped by user.", "Stoppat."));
            }
            let front_before = pc.front();
            let starting = match thing {
                Thing::App { app, .. } => pc.start(&app.target),
                Thing::Folder(path) => pc.open_with_windows(&path.to_string_lossy()),
                Thing::Web(address) | Thing::Other(address) => pc.open_with_windows(address),
                Thing::Window(window) => return was_open((**window).clone()),
            };
            let browser = pc.usual_app("https").and_then(|app| app.exe).map(|exe| exe.to_string_lossy().into_owned());
            Waiting { browser: browser.unwrap_or_default(), ..Waiting::new(thing.clone(), app, host, starting, before, front_before, pc.now()) }
        }
    };
    let mut told = None;
    let mut tell = |what: &'static str| {
        if told.replace(what) != Some(what) {
            say(what);
        }
    };
    let mut since = pc.now();
    let started_at = since;
    const MAX_STARTING_WAIT: Duration = Duration::from_secs(120);
    let window = loop {
        if stop() {
            break None;
        }
        let long = pc.now() - since > Duration::from_secs(2);
        if let Some(starting) = &wait.starting {
            if pc.now() - started_at > MAX_STARTING_WAIT {
                break None;
            }
            match starting.done(Duration::from_millis(50)) {
                Some(process) => {
                    wait.process = process?;
                    wait.starting = None;
                    since = pc.now();
                    wait.began = since;
                }
                // Nobody else can answer that question, and Glide can't even see it.
                None if pc.asks_permission() => tell(t("Windows is asking you for permission…", "Windows ber dig om lov…")),
                None if long => tell(t("Waiting for it to open…", "Väntar på att det öppnas…")),
                None => {}
            }
            continue;
        }
        // What was started may also ask for it later on, and nothing comes up before they
        // have answered. What they press then says nothing about where they work.
        if pc.asks_permission() {
            tell(t("Windows is asking you for permission…", "Windows ber dig om lov…"));
            pc.rest(Duration::from_millis(50));
            pc.pressed();
            (since, wait.began, wait.front) = (pc.now(), pc.now(), None);
            continue;
        }
        let windows = pc.windows();
        let now = pc.now();
        if pc.pressed() {
            wait.pressed = Some(now);
        }
        if wait.process.is_some_and(|process| !pc.is_running(process)) {
            // It may have handed over to another one.
            wait.process = None;
        }
        if let Some(window) = wait.look(&windows, pc.front(), now) {
            break Some(window.clone());
        }
        let patience = if wait.first.is_some() { FOR_THE_NEXT } else { FOR_A_WINDOW };
        if now - since > patience {
            break wait.first.and_then(|(hwnd, _)| windows.into_iter().find(|w| w.hwnd == hwnd));
        }
        if long {
            tell(t("Waiting for it to open…", "Väntar på att det öppnas…"));
        }
        pc.rest(Duration::from_millis(25));
    };
    let unfinished = window.as_ref().is_some_and(|w| w.looks_unfinished() && wait.is_new(w));
    let pressed = wait.pressed;
    if window.is_none() || unfinished {
        started.lock().unwrap_or_else(|e| e.into_inner()).push(wait);
    }
    let in_front = window.as_ref().is_some_and(|w| bring_forward(pc, w, pressed, stop, busy));
    Ok(Opened { window: window.map(where_it_is), was_open: false, in_front, name, unfinished })
}

/// Someone who has just written “öppna Slack” in Glide's own bar may go straight on. Listens
/// for a moment, and says when they last pressed a key.
fn goes_on_writing(pc: &dyn Pc, stop: &dyn Fn() -> bool) -> Option<Instant> {
    let (front, until) = (pc.front(), pc.now() + Duration::from_millis(300));
    let in_glide = !pc.windows().iter().any(|w| w.hwnd == front);
    // The first answer only tells what to count from.
    pc.pressed();
    while in_glide && pc.now() < until && !stop() {
        pc.rest(Duration::from_millis(25));
        if pc.pressed() {
            return Some(pc.now());
        }
    }
    None
}

/// Put a window in front, but never while the person writes somewhere: their next letters
/// would end up in it. Someone who has begun to write in Glide's bar may stop to think.
fn bring_forward(pc: &dyn Pc, window: &WindowInfo, mut pressed: Option<Instant>, stop: &dyn Fn() -> bool, busy: &dyn Fn() -> bool) -> bool {
    loop {
        if pc.pressed() {
            pressed = Some(pc.now());
        }
        let writes = pc.front() != window.hwnd && (busy() || pressed.is_some_and(|at| pc.now() - at < STILL_WRITES));
        if !writes || stop() {
            return pc.bring_forward(window.hwnd, stop);
        }
        pc.rest(Duration::from_millis(25));
    }
}

/// Many apps move to where they were last time just after they come up.
fn where_it_is(window: WindowInfo) -> WindowInfo {
    let monitor_index = system::monitor_for_window(window.hwnd).map_or(window.monitor_index, |m| m.index);
    WindowInfo { monitor_index, ..window }
}

/// The app whose window it is, or the program that shows it for others. That one may
/// have windows already, so each folder and each page is opened anew.
fn shown_by(pc: &dyn Pc, thing: &Thing) -> (Option<AppEntry>, Option<AppEntry>) {
    let explorer = || windows_program("explorer.exe");
    match thing {
        Thing::App { app, .. } => {
            let file = app.exe.as_deref().map(|exe| exe.to_string_lossy().into_owned()).unwrap_or_default();
            // A shortcut can also lead to a page or a document.
            let host = match app.exe_name().as_deref() {
                Some("explorer.exe") => Some((**app).clone()),
                _ if is_program(&file) => None,
                // A game's address leads to the store's app, which isn't where it comes up.
                _ if is_a_game(&file) => None,
                _ => opens_with(pc, &file),
            };
            (host.is_none().then(|| (**app).clone()), host)
        }
        Thing::Web(_) => (None, pc.usual_app("https")),
        Thing::Folder(_) => (None, explorer()),
        Thing::Other(path) if Path::new(path).is_dir() => (None, explorer()),
        Thing::Other(address) => (None, opens_with(pc, address)),
        Thing::Window(_) => (None, None),
    }
}

/// Whether two names led to the same thing. The second one may come from someone else:
/// first Whisper heard it, and then the AI asks for it.
fn same(a: &Thing, b: &Thing) -> bool {
    let plain = |address: &str| {
        let page = address.trim_start_matches("https://").trim_end_matches('/').to_lowercase();
        page.strip_prefix("www.").unwrap_or(&page).to_string()
    };
    match (a, b) {
        (Thing::App { app: a, .. }, Thing::App { app: b, .. }) => {
            a.target == b.target || (a.exe.is_some() && a.exe == b.exe && !a.one_of_several && !b.one_of_several)
        }
        (Thing::Folder(a), Thing::Folder(b)) => a == b,
        (Thing::Web(a), Thing::Web(b)) | (Thing::Other(a), Thing::Other(b)) => plain(a) == plain(b),
        _ => false,
    }
}

/// Looking for the window of something that has been started.
struct Waiting {
    thing: Thing,
    app: Option<AppEntry>,
    /// The program that shows a web page, a folder or a file.
    host: Option<AppEntry>,
    /// Until Windows has told how it went.
    starting: Option<Starting>,
    /// The program file of the person's browser.
    browser: String,
    /// The process that was started, for as long as it runs and if Windows told.
    process: Option<u32>,
    before: Vec<WindowInfo>,
    front_before: u64,
    /// The one behind Glide, which comes forward when Glide steps aside.
    next_in_line: Option<u64>,
    /// When someone asked for it.
    asked: Instant,
    /// When it was started.
    began: Instant,
    /// A splash screen, and since when it's up.
    first: Option<(u64, Instant)>,
    /// The window in front, and since when.
    front: Option<(u64, Instant)>,
    /// When the person last clicked or pressed a key.
    pressed: Option<Instant>,
}

impl Waiting {
    /// How long a small first window may be all there is before it counts.
    const ONLY_THAT: Duration = Duration::from_secs(8);

    fn new(
        thing: Thing,
        app: Option<AppEntry>,
        host: Option<AppEntry>,
        starting: Starting,
        before: Vec<WindowInfo>,
        front_before: u64,
        now: Instant,
    ) -> Self {
        let next = before.iter().find(|w| !w.minimized && !w.on_top).map(|w| w.hwnd);
        Self {
            thing,
            app,
            host,
            starting: Some(starting),
            browser: String::new(),
            process: None,
            next_in_line: next.filter(|_| !before.iter().any(|w| w.hwnd == front_before)),
            before,
            front_before,
            asked: now,
            began: now,
            first: None,
            front: None,
            pressed: None,
        }
    }

    fn is_new(&self, window: &WindowInfo) -> bool {
        !self.before.iter().any(|b| b.hwnd == window.hwnd)
    }

    fn look<'w>(&mut self, windows: &'w [WindowInfo], front: u64, now: Instant) -> Option<&'w WindowInfo> {
        let since = match self.front {
            Some((hwnd, since)) if hwnd == front => since,
            _ => now,
        };
        self.front = Some((front, since));
        let stays = now - since >= STAYS;
        let of_host = |w: &&WindowInfo| {
            self.host.as_ref().is_some_and(|host| match &host.exe {
                Some(exe) => {
                    w.path.eq_ignore_ascii_case(&exe.to_string_lossy())
                        && !w.app_id().is_some_and(|its| host.id().is_some_and(|id| another_profile(&its, id)))
                }
                None => belongs(w, host),
            })
        };
        let its_own = |w: &&WindowInfo| {
            self.process == Some(w.pid)
                // Something was just started, so the title is enough even in a launcher's window.
                || self.app.as_ref().is_some_and(|app| belongs(w, app) || title_names_app(w, &app.name))
                || of_host(w)
        };
        let new: Vec<&WindowInfo> = windows.iter().filter(|w| self.is_new(w)).collect();
        if let Some(window) = new.iter().find(|w| its_own(w) && !w.looks_unfinished()) {
            return Some(window);
        }
        // When the person brings something up, they use the mouse or the keys.
        let by_itself = self.pressed.is_none_or(|at| since > at + HANDED_OVER);
        // Whatever comes up and stays in front is what was opened, such as a sign-in.
        if let Some(window) = new.iter().find(|w| w.hwnd == front && stays && by_itself && !w.looks_unfinished()) {
            return Some(window);
        }
        let old_in_front = windows.iter().find(|w| w.hwnd == front && !self.is_new(w));
        // An app that was running already may show a window it had.
        if let Some(window) = old_in_front.filter(|w| self.app.as_ref().is_some_and(|app| belongs(w, app))) {
            return Some(window);
        }
        // A launcher may end at once and let another program bring forward a window it
        // had.
        let was_next = front == self.front_before || Some(front) == self.next_in_line;
        // A browser, or Explorer, that was in front already gets a new tab, and another
        // title. A page may change its title for reasons of its own, too, such as a new
        // message, while a web app is about to show a window of its own.
        let late = now - self.began >= IN_AN_OLD_ONE;
        let shows_it = |w: &WindowInfo| {
            let beside = |exe: &Path| exe.parent().is_some_and(|folder| Path::new(&w.path).parent() == Some(folder));
            self.app.as_ref().is_some_and(|app| title_names_app(w, &app.name) || (late && app.exe.as_deref().is_some_and(beside)))
        };
        let new_tab = old_in_front.is_some_and(|w| {
            (w.path.eq_ignore_ascii_case(&self.browser) || w.exe_name.eq_ignore_ascii_case("explorer.exe"))
                && self.before.iter().any(|b| b.hwnd == w.hwnd && b.title != w.title)
                && shows_it(w)
        });
        let handed_over = self.host.is_none() && self.process.is_none() && by_itself && (!was_next || new_tab);
        if let Some(window) = old_in_front.filter(|_| handed_over && now - since >= HANDED_OVER) {
            return Some(window);
        }
        // A page or a folder may come up in a window that was there. Then that one
        // comes forward or gets another title.
        let changed = |w: &&WindowInfo| {
            w.hwnd == front && (front != self.front_before || self.before.iter().any(|b| b.hwnd == w.hwnd && b.title != w.title))
        };
        let of_host: Vec<&WindowInfo> = windows.iter().filter(|w| !self.is_new(w) && of_host(w)).collect();
        if let Some(window) = of_host.iter().find(|w| changed(w) && stays) {
            return Some(window);
        }
        if let Some(window) = of_host.first().filter(|_| now - self.began >= IN_AN_OLD_ONE) {
            return Some(window);
        }
        let small = new.iter().find(|w| its_own(w) || (w.hwnd == front && stays && by_itself));
        match (small, self.first) {
            (Some(window), Some((hwnd, since))) if window.hwnd == hwnd => {
                (now - since >= Self::ONLY_THAT).then_some(*window)
            }
            (Some(window), _) => {
                self.first = Some((window.hwnd, now));
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_index::AppIndex;
    use std::cell::RefCell;

    /// The windows on it, and which one is in front.
    type Screen = (Vec<WindowInfo>, u64);
    type Outcome = Result<Option<u32>, Said>;

    /// A PC with apps of its own, where nothing is really started and time goes by
    /// without waiting.
    struct MadeUp {
        index: AppIndex,
        /// What can be seen so many milliseconds after something was started.
        shows: Box<dyn Fn(Option<u64>) -> Screen>,
        elsewhere: Vec<WindowInfo>,
        /// When the person presses a key, in the same time.
        presses: RefCell<Vec<u64>>,
        /// While Windows asks them for permission, in the same time.
        asks: std::ops::Range<u64>,
        /// And while something half-written stands in Glide's bar.
        busy: std::ops::Range<u64>,
        /// When the process that was started ends.
        ends: u64,
        /// How it goes to start something. `None` when Windows hasn't said yet.
        outcome: RefCell<Option<Outcome>>,
        not_said: RefCell<Vec<std::sync::mpsc::Sender<Outcome>>>,
        clock: Cell<Instant>,
        /// Time goes from here also when nothing is started, and `pressed` only tells what is
        /// new since the last time it was asked, as on a real PC.
        real_since: Option<Instant>,
        asked_before: Cell<bool>,
        started: RefCell<Vec<(Instant, String)>>,
        /// When a window was put in front, in milliseconds since the first start.
        brought: RefCell<Vec<u64>>,
        remembered: Mutex<Vec<Waiting>>,
    }

    impl MadeUp {
        fn new(apps: &[AppEntry], shows: impl Fn(Option<u64>) -> Screen + 'static) -> Self {
            Self {
                index: AppIndex { entries: apps.to_vec() },
                shows: Box::new(shows),
                elsewhere: Vec::new(),
                presses: RefCell::default(),
                asks: 0..0,
                busy: 0..0,
                ends: 0,
                outcome: RefCell::new(Some(Ok(None))),
                not_said: RefCell::default(),
                clock: Cell::new(Instant::now()),
                real_since: None,
                asked_before: Cell::new(false),
                started: RefCell::default(),
                brought: RefCell::default(),
                remembered: Mutex::default(),
            }
        }

        /// Milliseconds since the first start.
        fn ms(&self) -> Option<u64> {
            let first = self.real_since.or_else(|| self.started.borrow().first().map(|(at, _)| *at))?;
            Some((self.clock.get() - first).as_millis() as u64)
        }

        fn begin(&self, what: &str) -> Starting {
            self.started.borrow_mut().push((self.clock.get(), what.to_string()));
            let (tell, starting) = Starting::pretended();
            match self.outcome.borrow().clone() {
                Some(outcome) => tell.send(outcome).unwrap(),
                None => self.not_said.borrow_mut().push(tell),
            }
            starting
        }

        fn open(&self, name: &str, stop: impl Fn() -> bool) -> Result<Opened, Said> {
            let busy = || self.ms().is_some_and(|ms| self.busy.contains(&ms));
            open_on(self, &self.remembered, &meant(self, name, false)?, &stop, &busy, &|_| {})
        }

        fn times_started(&self) -> usize {
            self.started.borrow().len()
        }
    }

    impl Pc for MadeUp {
        fn app(&self, name: &str, allow_all: bool) -> Option<Found> {
            self.index.find(name, allow_all)
        }

        fn app_for(&self, word: &str, _: bool) -> Option<AppEntry> {
            self.index.find_for(word)
        }

        fn needs_allow_everything(&self, name: &str) -> bool {
            self.index.find(name, true).is_some() && self.index.find(name, false).is_none()
        }

        fn closest(&self, name: &str, allow_all: bool) -> Vec<String> {
            self.index.closest(name, allow_all)
        }

        fn is_an_apps(&self, window: &WindowInfo) -> bool {
            self.index.entries.iter().any(|app| app.exe.as_deref() == Some(Path::new(&window.path)))
        }

        fn usual_app(&self, kind: &str) -> Option<AppEntry> {
            match kind {
                "https" => Some(app("Browser", BROWSER)),
                "ms-settings" => Some(app("Settings", r"C:\Settings\settings.exe")),
                "notes" => Some(app("Notes", r"C:\Notes\notes.exe")),
                ".xlsx" => Some(app("Sheets", r"C:\Sheets\sheets.exe")),
                "com.epicgames.launcher" => Some(app("Epic Games Launcher", CLIENT)),
                _ => None,
            }
        }

        fn windows(&self) -> Vec<WindowInfo> {
            (self.shows)(self.ms()).0
        }

        fn windows_elsewhere(&self) -> Vec<WindowInfo> {
            self.elsewhere.clone()
        }

        fn front(&self) -> u64 {
            (self.shows)(self.ms()).1
        }

        fn start(&self, target: &AppTarget) -> Starting {
            self.begin(&format!("{target:?}"))
        }

        fn open_with_windows(&self, what: &str) -> Starting {
            self.begin(what)
        }

        fn bring_forward(&self, _: u64, _: &dyn Fn() -> bool) -> bool {
            self.brought.borrow_mut().extend(self.ms());
            true
        }

        fn is_running(&self, _: u32) -> bool {
            self.ms().is_some_and(|ms| ms < self.ends)
        }

        fn pressed(&self) -> bool {
            let now = self.ms().unwrap_or(0);
            let before = self.presses.borrow().len();
            self.presses.borrow_mut().retain(|at| *at > now);
            let new = self.presses.borrow().len() < before;
            new && (self.asked_before.replace(true) || self.real_since.is_none())
        }

        fn asks_permission(&self) -> bool {
            self.ms().is_some_and(|ms| self.asks.contains(&ms))
        }

        fn now(&self) -> Instant {
            self.clock.get()
        }

        fn rest(&self, time: Duration) {
            self.clock.set(self.clock.get() + time);
        }
    }

    const BROWSER: &str = r"C:\Browser\browser.exe";
    const CLIENT: &str = r"C:\Epic Games\Launcher\EpicGamesLauncher.exe";

    fn never() -> bool {
        false
    }

    fn window(hwnd: u64, path: &str, title: &str) -> WindowInfo {
        WindowInfo {
            hwnd,
            pid: 100 + hwnd as u32,
            exe_name: path.rsplit('\\').next().unwrap().into(),
            path: path.into(),
            title: title.into(),
            minimized: false,
            monitor_index: 0,
            framed: true,
            on_top: false,
        }
    }

    fn app(name: &str, exe: &str) -> AppEntry {
        AppEntry::new(name, AppTarget::StartMenu(name.into()), Some(PathBuf::from(exe)), Source::StartMenu)
    }

    #[test]
    fn a_web_address_is_told_from_an_app_and_a_file() {
        for (text, address) in [
            ("svt.se", "https://svt.se"),
            ("www.aftonbladet.se/sport", "https://www.aftonbladet.se/sport"),
            ("https://youtube.com/results?search_query=katter", "https://youtube.com/results?search_query=katter"),
            ("http://example.com", "https://example.com"),
            ("räksmörgås.se", "https://räksmörgås.se"),
            ("https://example.com/setup.exe", "https://example.com/setup.exe"),
            ("https://youtu.be/dQw4w9WgXcQ", "https://youtu.be/dQw4w9WgXcQ"),
            ("linear.app", "https://linear.app"),
            ("www.gov.md", "https://www.gov.md"),
            // What someone searches for, however an AI writes it.
            ("youtube.com/results?search_query=don't+stop+me+now", "https://youtube.com/results?search_query=don%27t+stop+me+now"),
            ("google.com/search?q=\"bästa pizzan\" i stan", "https://google.com/search?q=%22bästa%20pizzan%22%20i%20stan"),
        ] {
            assert_eq!(web_address(text).as_deref(), Some(address), "{text}");
        }
        for text in [
            "spotify", "notepad.exe", "rapport.pdf", "setup.msi", r"C:\Windows\System32\cmd.exe", "file:///C:/x.html",
            "javascript:alert(1)", "https://user:pass@example.com", "ms-settings:display", "192.168.1.1", "svt.se nyheter",
            "https://", "a.b", ".se", "svt..se", "\\\\server.se\\share", "example.com:8080", "",
            // Files, whose names stay on the PC.
            "budget.csv", "readme.md", "index.html", "main.rs", "film.mov", "data.json", "script.sh", "setup.iso", "bild.webp",
            "rapport.odt", "arkiv.7z", "www.md",
        ] {
            assert_eq!(web_address(text), None, "{text}");
        }
    }

    #[test]
    fn what_was_heard_wrong_is_known_when_an_ai_wants_something_else() {
        let recorder = AppEntry::new(
            "Ljudinspelaren",
            AppTarget::StartMenu("Microsoft.WindowsSoundRecorder_8wekyb3d8bbwe!App".into()),
            None,
            Source::StartMenu,
        );
        let names = [
            "Spotify", "Mediespelaren", "Microsoft Edge", "Google Chrome", "YouTube Music", "WhatsApp", "Facebook", "Outlook", "Mail",
            "Settings", "Canva",
        ];
        let mut apps: Vec<AppEntry> = names.iter().map(|name| app(name, r"C:\x.exe")).chain([recorder]).collect();
        let pc = MadeUp::new(&apps, |_| (Vec::new(), 0));
        for (asked, wants, theirs) in [
            // This really happened.
            ("ljudspelaren", "spotify", Some("Ljudinspelaren")),
            ("ljudspelaren", "Mediespelaren", Some("Ljudinspelaren")),
            ("ljudspelaren", "vlc", Some("Ljudinspelaren")),
            ("ljudspelaren", "https://www.svt.se", Some("Ljudinspelaren")),
            ("facebok", "x.com", Some("Facebook")),
            // The same one, however the AI writes it.
            ("ljudspelaren", "Ljudinspelaren", None),
            ("ljudspelaren", "sound recorder", None),
            ("ljudspelaren", "ljudspelaren", None),
            ("sportify", "spotify", None),
            ("facebok", "facebook.com", None),
            ("canvas", "canvas.kth.se", None),
            // They said just that, and the AI goes on with what comes after it.
            ("chrome", "svt.se", None),
            ("edge", "chrome", None),
            ("whatsapp i webbläsaren", "web.whatsapp.com", None),
            ("youtube", "youtube.com/results?search_query=katter", None),
            ("facebook messenger", "messenger.com", None),
            ("outlook", "gmail.com", None),
            ("system preferences", "ms-settings:display", None),
            // Nothing here is called that.
            ("banken", "swedbank.se", None),
            ("facebook", "facebook.com", None),
            // What it's for, and not what it's called.
            ("mejlen", "gmail.com", None),
            ("musiken", "youtube.com", None),
            ("webbläsaren", "chrome", None),
            ("bilder", "Mediespelaren", None),
        ] {
            assert_eq!(another(&pc, asked, wants, true).as_deref(), theirs, "{asked}: {wants}");
        }
        // Both are called almost what was heard, and the AI has heard it, too.
        apps.push(app("Ljudspelarna", r"C:\y.exe"));
        let pc = MadeUp::new(&apps, |_| (Vec::new(), 0));
        for wants in ["Ljudinspelaren", "Ljudspelarna"] {
            assert_eq!(another(&pc, "ljudspelaren", wants, true), None, "{wants}");
        }
        // An app that is called just that.
        apps.push(app("Ljudspelare", r"C:\z.exe"));
        let pc = MadeUp::new(&apps, |_| (Vec::new(), 0));
        assert_eq!(another(&pc, "ljudspelaren", "spotify", true), None);
    }

    #[test]
    fn a_window_is_never_taken_for_an_app_it_only_mentions() {
        let chrome = app("Google Chrome", r"C:\Program Files\Google\Chrome\Application\chrome.exe");
        let photoshop = app("Adobe Photoshop 2026", r"C:\Program Files\Adobe\Photoshop\Photoshop.exe");
        let discord = app("Discord", r"C:\Users\Me\AppData\Local\Discord\Update.exe");
        let manager = app("Hyper-V Manager", r"C:\Windows\System32\mmc.exe");
        for (path, title, of) in [
            (r"C:\Program Files\Google\Chrome\Application\chrome.exe", "Photoshop tutorial", vec!["Google Chrome"]),
            (r"C:\Program Files\Adobe\Photoshop\Photoshop.exe", "Untitled-1 @ 100 %", vec!["Adobe Photoshop 2026"]),
            (r"C:\Windows\explorer.exe", "Discord", vec![]),
            (r"C:\Programs\Code.exe", "discord.rs - bot", vec![]),
            (r"C:\Users\Me\AppData\Local\Discord\app-1.0.9\Discord.exe", "#allmänt", vec!["Discord"]),
            (r"C:\Windows\System32\mmc.exe", "Hyper-V Manager", vec!["Hyper-V Manager"]),
            (r"C:\Windows\System32\mmc.exe", "Tjänster", vec![]),
        ] {
            let window = window(1, path, title);
            let owners: Vec<&str> = [&chrome, &photoshop, &discord, &manager]
                .into_iter()
                .filter(|app| belongs(&window, app))
                .map(|app| app.name.as_str())
                .collect();
            assert_eq!(owners, of, "{path} {title}");
        }
    }

    /// Two shortcuts can lead to the same program, such as a wallet with real money and
    /// one for tests.
    #[test]
    fn a_window_of_the_same_program_may_be_another_apps() {
        const WALLET: &str = r"C:\Program Files\Wallet\wallet-4.8.exe";
        let real = app("Wallet", WALLET);
        let mut test = app("Wallet Testnet", WALLET);
        test.one_of_several = true;
        let its = |title: &str, app: &AppEntry| belongs(&window(1, WALLET, title), app);
        assert!(its("Wallet 4.8 - savings", &real) && !its("Wallet 4.8 - savings", &test));
        assert!(its("Wallet Testnet 4.8 - savings", &test));

        // Windows' own consoles are files that the same program shows.
        const CONSOLE: &str = r"C:\Windows\System32\mmc.exe";
        let services = app("Tjänster", r"C:\Windows\System32\services.msc");
        let devices = app("Enhetshanteraren", r"C:\Windows\System32\devmgmt.msc");
        assert!(belongs(&window(1, CONSOLE, "Tjänster"), &services) && !belongs(&window(1, CONSOLE, "Tjänster"), &devices));
        assert!(belongs(&window(1, CONSOLE, "Device Manager"), &devices), "Windows may be in English");
        assert!(!belongs(&window(1, r"C:\Mail\mail.exe", "Tjänster"), &services));
    }

    #[test]
    fn an_app_on_another_desktop_is_open_too() {
        let planner = window(5, r"C:\Planner\planner.exe", "This week");
        let pc = MadeUp { elsewhere: vec![planner], ..MadeUp::new(&[app("Planner", r"C:\Planner\planner.exe")], |_| (Vec::new(), 0)) };
        let opened = pc.open("Planner", never).unwrap();
        assert_eq!((opened.window.map(|w| w.hwnd), opened.was_open, pc.times_started()), (Some(5), true, 0));
    }

    /// What a name led to, in a word or two.
    fn led_to(pc: &MadeUp, name: &str, allow_all: bool) -> String {
        match meant(pc, name, allow_all) {
            Ok(Thing::App { app, only_like, .. }) => format!("{}{}", app.name, if only_like { ", only like it" } else { "" }),
            Ok(Thing::Folder(path)) => format!("folder {}", path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()),
            Ok(Thing::Web(address)) => address,
            Ok(Thing::Other(address)) => format!("Windows' {address}"),
            Ok(Thing::Window(window)) => format!("window of {}", window.exe_name),
            Err(why) => why.english,
        }
    }

    #[test]
    fn whoever_asks_hears_what_it_is_called_here() {
        let pc = MadeUp::new(&[app("Notepad", r"C:\Notepad\notepad.exe"), app("OBS Studio", r"C:\OBS\obs64.exe")], |_| (Vec::new(), 0));
        for (asked, name) in [("OBS", Some("OBS Studio")), ("obs studio", None), ("the Notepad app", None), ("notepad.exe", None)] {
            assert_eq!(pc.open(asked, never).unwrap().name.as_deref(), name, "{asked}");
        }
        assert_eq!(led_to(&pc, "Android Studio", true), "There’s no app called “Android Studio” on this PC. The closest: OBS Studio.");
    }

    #[test]
    fn what_is_no_app_gets_an_answer_that_helps() {
        let id = "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App".to_string();
        let terminal = AppEntry::new("Terminal", AppTarget::StartMenu(id), None, Source::StartMenu);
        let pc = MadeUp::new(&[terminal, app("Browser", BROWSER)], |_| (Vec::new(), 0));
        for (name, answer) in [
            ("notion.so", "with https:// in front"),
            ("bit.ly/abc", "with https:// in front"),
            ("localhost:3000", "with https:// in front"),
            ("budget.xlsx", "give its whole path"),
            (r"Downloads\report.pdf", "give its whole path"),
            (r"C:\Glide test\not here.xlsx", "isn’t there. Check the path"),
            ("zoommtg://zoom.us/join", "Windows has nothing that can open"),
            ("ms-settings:bluetooth", "Windows' ms-settings:bluetooth"),
            ("shell:startup", "folder shell:startup"),
            (r"C:\", r"Windows' C:\"),
        ] {
            let told = led_to(&pc, name, true);
            assert!(told.contains(answer), "{name}: {told}");
            assert!(!told.contains("any more"), "nobody has looked for it: {told}");
        }
        // Without Allow everything there are no paths and no shells.
        assert!(!led_to(&pc, "budget.xlsx", false).contains("path"));
        assert!(led_to(&pc, r"C:\", false).contains("no app"));
        assert!(led_to(&pc, "ms-settings:bluetooth", false).contains("no app"));
        for shell in ["terminal", "Terminalen", "Windows Terminal", "the terminal app"] {
            assert!(led_to(&pc, shell, false).contains("only opens it with Allow everything on"), "{shell}");
            assert_eq!(led_to(&pc, shell, true), "Terminal", "{shell}");
        }
    }

    /// These are on every Windows, whatever is in its Start menu.
    #[test]
    fn some_things_are_on_every_pc() {
        let pc = MadeUp::new(&[app("Spotify", r"C:\Spotify\spotify.exe")], |_| (Vec::new(), 0));
        for bin in ["Papperskorgen", "Recycle Bin", "the recycle bin"] {
            assert_eq!(led_to(&pc, bin, false), "folder shell:RecycleBinFolder", "{bin}");
        }
        let music = shell::known_folder(KnownFolder::Music).unwrap();
        for folder in ["Musikmappen", "music folder", "my music folder"] {
            assert!(matches!(meant(&pc, folder, false), Ok(Thing::Folder(path)) if path == music), "{folder}");
        }
        assert_eq!(led_to(&pc, "musik", false), "Spotify");
        assert_eq!(led_to(&pc, "devmgmt.msc", true), "devmgmt.msc");
    }

    #[test]
    fn a_program_that_is_only_a_file_is_found_by_its_window() {
        let windows = vec![
            window(1, r"C:\Windows\explorer.exe", "Rufus"),
            window(2, BROWSER, "How to use Notes"),
            window(3, r"D:\Downloads\rufus-4.5p.exe", "Rufus 4.5 (Portable)"),
            window(4, r"D:\Code\target\debug\sketchpad.exe", "Untitled"),
            window(5, r"C:\Windows\System32\cmd.exe", "Server log"),
            window(6, r"C:\Mail\mail.exe", "Inbox - Mail"),
        ];
        let pc = MadeUp::new(&[app("Post", r"C:\Mail\mail.exe"), app("Browser", BROWSER)], move |_| (windows.clone(), 1));
        for (name, window) in [("Rufus", 3), ("Rufus-appen", 3), ("rufus.exe", 3), ("sketchpad", 4), ("Sketch Pad", 4)] {
            let found = pc.open(name, never).unwrap();
            assert_eq!((found.window.map(|w| w.hwnd), found.was_open, pc.times_started()), (Some(window), true, 0), "{name}");
        }
        assert_eq!(led_to(&pc, "server log", true), "window of cmd.exe");
        for not in ["server log", "Sketch", "it", "den här", "Inbox", "How to use"] {
            assert!(led_to(&pc, not, false).contains("no app"), "{not}");
        }
    }

    fn waiting(app: Option<&AppEntry>, host: Option<&AppEntry>, before: &[WindowInfo], began: Instant) -> Waiting {
        let (app, host, starting) = (app.cloned(), host.cloned(), Starting::pretended().1);
        let new = Waiting::new(Thing::Other("made up".into()), app, host, starting, before.to_vec(), before[0].hwnd, began);
        Waiting { starting: None, process: Some(9), ..new }
    }

    /// A tool's own Chrome has the same program file as the person's.
    #[test]
    fn a_browser_that_a_tool_controls_is_not_the_persons() {
        for (its, id, other) in [
            ("Chrome.mcpchrome1234.Default", "Chrome", true),
            ("Chrome.UserData.Profile1", "Chrome", false),
            ("Chrome", "Chrome", false),
            ("ChromeBeta", "Chrome", false),
            ("com.squirrel.slack.slack", "Slack", false),
        ] {
            assert_eq!(another_profile(its, id), other, "{its}");
        }
    }

    #[test]
    fn a_folder_that_opens_is_not_the_one_that_was_there() {
        let explorer = AppEntry::new("explorer", AppTarget::Exe(r"C:\Windows\explorer.exe".into()), None, Source::AppPaths);
        let old = window(1, r"C:\Windows\explorer.exe", "Bilder - Utforskaren");
        let new = window(2, r"C:\Windows\explorer.exe", "Hämtade filer - Utforskaren");
        let before = [old.clone()];
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let fresh = || waiting(None, Some(&explorer), &before, start);
        let found = |window: Option<&WindowInfo>| window.map(|w| w.hwnd);

        // The old one is in front all the time, and the new one comes up behind it.
        let mut wait = fresh();
        assert_eq!(found(wait.look(&before, 1, at(0))), None);
        assert_eq!(found(wait.look(&before, 1, at(1600))), None);
        assert_eq!(found(wait.look(&[old.clone(), new], 1, at(1700))), Some(2));

        // It comes up in a new tab of the old one.
        let tab = WindowInfo { title: "Hämtade filer - Utforskaren".into(), ..old };
        let mut wait = fresh();
        assert_eq!(found(wait.look(&before, 1, at(0))), None);
        assert_eq!(found(wait.look(std::slice::from_ref(&tab), 1, at(500))), Some(1));

        // Nothing tells. The folder was open already.
        assert_eq!(found(fresh().look(&before, 1, at(2600))), Some(1));
    }

    #[test]
    fn the_real_window_is_waited_for() {
        let photoshop = app("Photoshop", r"C:\Program Files\Adobe\Photoshop\Photoshop.exe");
        let other = window(1, r"C:\Windows\explorer.exe", "Dokument");
        let splash = WindowInfo { framed: false, ..window(2, r"C:\Program Files\Adobe\Photoshop\Photoshop.exe", "Photoshop") };
        let real = window(3, r"C:\Program Files\Adobe\Photoshop\Photoshop.exe", "Photoshop");
        let before = [other.clone()];
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let new = || waiting(Some(&photoshop), None, &before, start);

        let mut wait = new();
        // The person looks at something else in the meantime. That isn't the app.
        assert!(wait.look(&before, 1, at(0)).is_none());
        assert!(wait.look(&before, 1, at(5000)).is_none());
        let with_splash = [splash.clone(), other.clone()];
        assert!(wait.look(&with_splash, 2, at(5100)).is_none(), "it's still loading");
        assert!(wait.first.is_some());
        let both = [real, splash.clone(), other.clone()];
        assert_eq!(wait.look(&both, 2, at(9000)).map(|w| w.hwnd), Some(3));

        // Some apps have no other window than one like that.
        let mut wait = new();
        assert!(wait.look(&with_splash, 2, at(0)).is_none());
        assert_eq!(wait.look(&with_splash, 2, at(8100)).map(|w| w.hwnd), Some(2));

        // A launcher with another name counts once it stays in front.
        let sign_in = window(4, r"C:\Program Files\Common\signin.exe", "Logga in");
        let mut wait = new();
        let windows = [sign_in, other];
        assert!(wait.look(&windows, 4, at(0)).is_none());
        assert_eq!(wait.look(&windows, 4, at(400)).map(|w| w.hwnd), Some(4));
    }

    /// Someone says “open the slow one”, goes on talking, and the AI asks for it again.
    #[test]
    fn what_has_been_started_is_waited_for_and_not_started_again() {
        let slow = app("Slow", r"C:\Slow\slow.exe");
        let mail = window(1, r"C:\Mail\mail.exe", "Inbox");
        let up = window(2, r"C:\Slow\slow.exe", "Slow");
        let pc = MadeUp::new(&[slow], {
            let mail = mail.clone();
            move |ms| if ms.is_some_and(|ms| ms >= 5000) { (vec![up.clone(), mail.clone()], 2) } else { (vec![mail.clone()], 1) }
        });
        let stopped = pc.open("Slow", || pc.ms().is_some_and(|ms| ms >= 1000)).unwrap();
        assert!(stopped.window.is_none() && !stopped.was_open && !stopped.in_front);
        let opened = pc.open("Slow", never).unwrap();
        assert_eq!((opened.window.map(|w| w.hwnd), opened.was_open, pc.times_started()), (Some(2), false, 1));
        // Now it's open, and nothing is remembered.
        let again = pc.open("Slow", never).unwrap();
        assert_eq!((again.window.map(|w| w.hwnd), again.was_open, pc.times_started()), (Some(2), true, 1));

        // One that never shows a window can be started again after half a minute.
        let quiet = app("Quiet", r"C:\Quiet\quiet.exe");
        let pc = MadeUp::new(&[quiet], move |_| (vec![mail.clone()], 1));
        assert!(pc.open("Quiet", never).unwrap().window.is_none());
        assert!((12_000..13_000).contains(&pc.ms().unwrap()));
        assert!(pc.open("Quiet", never).unwrap().window.is_none());
        assert_eq!(pc.times_started(), 1);
        pc.rest(Duration::from_secs(8));
        assert!(pc.open("Quiet", never).unwrap().window.is_none());
        assert_eq!(pc.times_started(), 2);
    }

    #[test]
    fn a_page_and_a_folder_are_not_opened_twice_either() {
        let old = window(1, BROWSER, "News");
        let pc = MadeUp::new(&[], move |ms| {
            let title = if ms.is_some_and(|ms| ms >= 2000) { "SVT Nyheter" } else { "News" };
            (vec![WindowInfo { title: title.into(), ..old.clone() }], 1)
        });
        let soon = || pc.ms().is_some_and(|ms| ms >= 500);
        assert!(pc.open("svt.se", soon).unwrap().window.is_none());
        let page = pc.open("https://www.svt.se/", never).unwrap();
        assert_eq!((page.window.map(|w| w.title), pc.times_started()), (Some("SVT Nyheter".into()), 1));
        // The page is there, so this is someone who wants it once more.
        pc.open("svt.se", never).unwrap();
        assert_eq!(pc.times_started(), 2);

        let explorer = shell::windows_file("explorer.exe").unwrap().to_string_lossy().into_owned();
        let pc = MadeUp::new(&[], move |ms| match ms {
            Some(2000..) => (vec![window(7, &explorer, "Hämtade filer")], 7),
            _ => (Vec::new(), 0),
        });
        let soon = || pc.ms().is_some_and(|ms| ms >= 500);
        assert!(pc.open("Hämtade filer", soon).unwrap().window.is_none());
        assert_eq!(pc.open("downloads", never).unwrap().window.map(|w| w.hwnd), Some(7));
        assert_eq!(pc.times_started(), 1);
    }

    #[test]
    fn an_error_means_that_nothing_was_started() {
        let pc = MadeUp::new(&[app("Tool", r"C:\Tool\tool.exe")], |_| (Vec::new(), 0));
        assert!(pc.open("Tool", || true).is_err(), "stopped before it began");
        assert_eq!(pc.times_started(), 0);
        // The person says no when Windows asks.
        *pc.outcome.borrow_mut() = Some(Err(said!("Windows asked for permission and didn’t get it.", "Nej.")));
        assert!(pc.open("Tool", never).is_err());
        assert!(pc.open("Tool", never).is_err());
        assert_eq!(pc.times_started(), 2, "the next try is a new one");
        // Someone goes on talking while Windows still asks. The question is still there.
        *pc.outcome.borrow_mut() = None;
        let asked = Cell::new(0);
        let soon = || asked.replace(asked.get() + 1) > 2;
        assert!(pc.open("Tool", soon).unwrap().window.is_none());
        pc.not_said.borrow()[0].send(Err(said!("Windows asked for permission and didn’t get it.", "Nej."))).unwrap();
        assert!(pc.open("Tool", never).is_err());
        assert_eq!(pc.times_started(), 3);
    }

    #[test]
    fn a_splash_screen_is_only_the_beginning() {
        let studio = app("Studio", r"C:\Studio\studio.exe");
        let splash = WindowInfo { framed: false, ..window(2, r"C:\Studio\studio.exe", "Studio") };
        let real = window(3, r"C:\Studio\studio.exe", "Untitled - Studio");
        let pc = MadeUp::new(std::slice::from_ref(&studio), {
            let splash = splash.clone();
            move |ms| match ms {
                Some(0..1000) | None => (Vec::new(), 0),
                Some(1000..15_000) => (vec![splash.clone()], 2),
                Some(_) => (vec![real.clone()], 3),
            }
        });
        let first = pc.open("Studio", never).unwrap();
        assert_eq!((first.window.map(|w| w.hwnd), first.unfinished, first.was_open), (Some(2), true, false));
        assert!((9000..10_000).contains(&pc.ms().unwrap()));
        let then = pc.open("Studio", never).unwrap();
        assert_eq!((then.window.map(|w| w.hwnd), then.unfinished, pc.times_started()), (Some(3), false, 1));
        // One that never has a frame and is open already is as finished as it gets.
        let pc = MadeUp::new(&[studio], move |_| (vec![splash.clone()], 2));
        let open = pc.open("Studio", never).unwrap();
        assert!(open.was_open && !open.unfinished && pc.times_started() == 0);
    }

    /// The game's launcher ends at once and brings the store forward, which was open
    /// behind the rest.
    #[test]
    fn a_launcher_may_hand_over_to_a_window_that_was_open() {
        let game = app("Game", r"D:\Game\Game Launcher.exe");
        let mail = window(1, r"C:\Mail\mail.exe", "Inbox");
        let store = window(2, r"C:\Store\store.exe", "Store");
        let hands_over = {
            let (mail, store) = (mail.clone(), store.clone());
            move |ms: Option<u64>| (vec![mail.clone(), store.clone()], if ms.is_some_and(|ms| ms >= 1500) { 2 } else { 1 })
        };
        let pc = MadeUp::new(std::slice::from_ref(&game), hands_over.clone());
        let opened = pc.open("Game", never).unwrap();
        assert_eq!((opened.window.map(|w| w.hwnd), opened.was_open), (Some(2), false));
        assert!((2500..2700).contains(&pc.ms().unwrap()), "{:?}", pc.ms());

        // A slow app is still loading, so the window has nothing to do with it.
        let pc = MadeUp { ends: u64::MAX, ..MadeUp::new(std::slice::from_ref(&game), hands_over.clone()) };
        *pc.outcome.borrow_mut() = Some(Ok(Some(9)));
        assert!(pc.open("Game", never).unwrap().window.is_none());

        // The person went there themselves.
        let pc = MadeUp::new(std::slice::from_ref(&game), hands_over);
        pc.presses.borrow_mut().push(1450);
        assert!(pc.open("Game", never).unwrap().window.is_none());

        // Glide was in front, and what is behind it comes forward when it steps aside.
        let pc = MadeUp::new(&[game], move |ms| {
            (vec![mail.clone(), store.clone()], if ms.is_some_and(|ms| ms >= 1500) { 1 } else { 99 })
        });
        assert!(pc.open("Game", never).unwrap().window.is_none());
    }

    /// A link in the Start menu opens in the browser that is there.
    #[test]
    fn a_shortcut_to_a_page_comes_up_in_the_browser() {
        let help = "https://example.com/help";
        let link = AppEntry::new("Tool on the web", AppTarget::StartMenu(help.into()), Some(help.into()), Source::StartMenu);
        let old = window(1, BROWSER, "News");
        let pc = MadeUp::new(&[link], move |ms| {
            let title = if ms.is_some_and(|ms| ms >= 1000) { "Help" } else { "News" };
            (vec![WindowInfo { title: title.into(), ..old.clone() }], 1)
        });
        let opened = pc.open("Tool on the web", never).unwrap();
        assert_eq!((opened.window.map(|w| w.title), opened.was_open), (Some("Help".into()), false));
    }

    #[test]
    fn a_folder_that_many_apps_share_says_nothing() {
        assert!(own_folder(Path::new(r"C:\Program Files\Adobe\Photoshop\Photoshop.exe")).is_some());
        for shared in [r"C:\Windows\System32\mmc.exe", r"C:\Program Files\a.exe", r"C:\a.exe"] {
            assert!(own_folder(Path::new(shared)).is_none(), "{shared}");
        }
    }

    // ------------------------------------------------------------ the second review

    /// Someone writes “öppna Slow⏎och skriv hej” in the bar without a pause. The window
    /// comes up in the middle of that.
    #[test]
    fn a_window_that_comes_up_leaves_the_keyboard_to_someone_who_writes() {
        const GLIDES_OWN: u64 = 99;
        let slow = app("Slow", r"C:\Slow\slow.exe");
        let (mail, up) = (window(1, r"C:\Mail\mail.exe", "Inbox"), window(2, r"C:\Slow\slow.exe", "Slow"));
        let pc = MadeUp::new(&[slow], move |ms| match ms {
            // Windows itself doesn't let it come in front of someone who writes.
            Some(2000..) => (vec![mail.clone(), up.clone()], GLIDES_OWN),
            _ => (vec![mail.clone()], GLIDES_OWN),
        });
        *pc.presses.borrow_mut() = (0..4000).step_by(150).collect();
        pc.open("Slow", never).unwrap();
        let brought = pc.brought.borrow().clone();
        assert!(brought.iter().all(|at| *at >= 3900), "put in front after {brought:?} ms, in the middle of a word");
    }

    /// “Öppna Slack⏎och svara Erik⏎”, when Slack is open.
    #[test]
    fn an_app_that_is_open_leaves_the_keyboard_to_someone_who_writes_too() {
        assert!(!ThisPc::new(0).pressed(), "nobody knows yet what is new");
        const GLIDES_OWN: u64 = 99;
        let (mail, slack) = (window(1, r"C:\Mail\mail.exe", "Inbox"), window(2, r"C:\Slack\slack.exe", "Slack"));
        let slack_app = app("Slack", r"C:\Slack\slack.exe");
        let after = |presses: Vec<u64>, front: u64| {
            let both = vec![mail.clone(), slack.clone()];
            let pc = MadeUp::new(std::slice::from_ref(&slack_app), move |_| (both.clone(), front));
            let pc = MadeUp { real_since: Some(pc.clock.get()), ..pc };
            *pc.presses.borrow_mut() = presses;
            assert!(pc.open("Slack", never).unwrap().was_open);
            let brought = pc.brought.borrow().first().copied();
            brought.unwrap()
        };
        // Enter, and then a letter every 150 ms for two seconds.
        assert!(after((0..2000).step_by(150).collect(), GLIDES_OWN) >= 1900);
        assert!(after(vec![0], GLIDES_OWN) <= 325, "nobody waits long for nothing");
        assert_eq!(after(vec![0], 1), 0, "someone asked aloud, and works in the mail");
    }

    /// The person goes on talking while something starts, and its sign-in comes up meanwhile.
    /// Windows knows of no app that it belongs to. Then the AI asks for it again.
    #[test]
    fn a_sign_in_that_came_up_meanwhile_is_still_its_own() {
        let (mail, sign_in) = (window(1, r"C:\Mail\mail.exe", "Inbox"), window(4, r"C:\Common\signin.exe", "Logga in"));
        let pc = MadeUp::new(&[app("Game", r"C:\Game\start.exe"), app("Mail", r"C:\Mail\mail.exe")], move |ms| match ms {
            Some(1200..) => (vec![sign_in.clone(), mail.clone()], 4),
            _ => (vec![mail.clone()], 1),
        });
        assert!(pc.open("Game", || pc.ms().is_some_and(|ms| ms >= 1000)).unwrap().window.is_none());
        pc.rest(Duration::from_millis(1500));
        assert_eq!(pc.open("Game", never).unwrap().window.map(|w| w.title), Some("Logga in".into()), "after {:?} ms", pc.ms());
    }

    /// While a slow app is loading, the person opens a chat themselves.
    #[test]
    fn what_the_person_opens_meanwhile_is_not_the_app() {
        let slow = app("Slow", r"C:\Slow\slow.exe");
        let (mail, chat) = (window(1, r"C:\Mail\mail.exe", "Inbox"), window(3, r"C:\Chat\chat.exe", "Anna"));
        let up = window(2, r"C:\Slow\slow.exe", "Slow");
        let pc = MadeUp::new(&[slow], move |ms| match ms {
            Some(6000..) => (vec![up.clone(), chat.clone(), mail.clone()], 2),
            Some(2000..) => (vec![chat.clone(), mail.clone()], 3),
            _ => (vec![mail.clone()], 1),
        });
        // The process that was started is still at it.
        let pc = MadeUp { ends: u64::MAX, ..pc };
        *pc.outcome.borrow_mut() = Some(Ok(Some(9)));
        pc.presses.borrow_mut().push(1900);
        let opened = pc.open("Slow", never).unwrap();
        assert_eq!(opened.window.map(|w| w.title), Some("Slow".into()), "what is typed next goes there");
    }

    /// It never comes up, and the chat still isn't it.
    #[test]
    fn nor_is_it_when_the_app_never_comes_up() {
        let (mail, chat) = (window(1, r"C:\Mail\mail.exe", "Inbox"), window(3, r"C:\Chat\chat.exe", "Anna"));
        let pc = MadeUp::new(&[app("Slow", r"C:\Slow\slow.exe")], move |ms| match ms {
            Some(2000..) => (vec![chat.clone(), mail.clone()], 3),
            _ => (vec![mail.clone()], 1),
        });
        pc.presses.borrow_mut().push(1900);
        assert!(pc.open("Slow", never).unwrap().window.is_none());
    }

    /// What was started asks for permission by itself, and the person takes their time.
    /// Then something with another name comes up.
    #[test]
    fn the_time_for_a_question_from_windows_doesnt_count() {
        let (mail, setup) = (window(1, r"C:\Mail\mail.exe", "Inbox"), window(4, r"C:\Temp\is-42.tmp", "Välj språk"));
        let pc = MadeUp::new(&[app("Tool Setup", r"C:\Downloads\tool-setup.exe")], move |ms| match ms {
            Some(16_000..) => (vec![setup.clone(), mail.clone()], 4),
            _ => (vec![mail.clone()], 1),
        });
        let pc = MadeUp { asks: 1000..15_500, ..pc };
        pc.presses.borrow_mut().push(15_490);
        assert_eq!(pc.open("Tool Setup", never).unwrap().window.map(|w| w.title), Some("Välj språk".into()));
        assert!(pc.ms().unwrap() < 17_000, "{:?}", pc.ms());
    }

    /// “Öppna Slow … och Quick”. The first one is still loading when the second is up, and
    /// then the AI asks for the first one again.
    #[test]
    fn another_app_that_has_come_up_since_is_not_the_first_one() {
        let (slow, quick) = (app("Slow", r"C:\Slow\slow.exe"), app("Quick", r"C:\Quick\quick.exe"));
        let mail = window(1, r"C:\Mail\mail.exe", "Inbox");
        let (up, other) = (window(2, r"C:\Slow\slow.exe", "Slow"), window(3, r"C:\Quick\quick.exe", "Quick"));
        let pc = MadeUp::new(&[slow, quick], move |ms| match ms {
            Some(8000..) => (vec![up.clone(), other.clone(), mail.clone()], 2),
            Some(2000..) => (vec![other.clone(), mail.clone()], 3),
            _ => (vec![mail.clone()], 1),
        });
        assert!(pc.open("Slow", || pc.ms().is_some_and(|ms| ms >= 1000)).unwrap().window.is_none());
        assert_eq!(pc.open("Quick", never).unwrap().window.map(|w| w.hwnd), Some(3));
        assert_eq!(pc.open("Slow", never).unwrap().window.map(|w| w.title), Some("Slow".into()));
    }

    /// Two apps go equally well by the name. One of them is open, with the person's work in it.
    #[test]
    fn of_two_with_the_same_name_the_one_that_is_open_comes_forward() {
        let photoshop = |year: u32| app(&format!("Adobe Photoshop {year}"), &format!(r"C:\Program Files\Adobe\Adobe Photoshop {year}\Photoshop.exe"));
        let new_outlook = "Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows".to_string();
        let new_outlook = AppEntry::new("Outlook", AppTarget::StartMenu(new_outlook), None, Source::StartMenu);
        let classic = app("Outlook (classic)", r"C:\Program Files\Microsoft Office\root\Office16\OUTLOOK.EXE");
        let photos = [app("Photos", r"C:\Photos\photos.exe"), app("Google Photos", r"C:\Google Photos\gphotos.exe")];
        for (asked, apps, exe, title, called) in [
            ("Photoshop", [photoshop(2025), photoshop(2026)], r"C:\Program Files\Adobe\Adobe Photoshop 2025\Photoshop.exe", "affisch.psd @ 100 %", Some("Adobe Photoshop 2025")),
            ("Photoshop", [photoshop(2025), photoshop(2026)], r"C:\Program Files\Adobe\Adobe Photoshop 2026\Photoshop.exe", "affisch.psd @ 100 %", None),
            ("Outlook", [new_outlook, classic], r"C:\Program Files\Microsoft Office\root\Office16\OUTLOOK.EXE", "Inkorgen - Anna - Outlook", Some("Outlook (classic)")),
            // Whoever asked has to hear which one it was.
            ("Photos", photos, r"C:\Google Photos\gphotos.exe", "Sommaren", Some("Google Photos")),
        ] {
            let (open, letter) = (window(5, exe, title), window(1, r"C:\Letter\letter.exe", "Letter"));
            let pc = MadeUp::new(&apps, move |_| (vec![letter.clone(), open.clone()], 1));
            let opened = pc.open(asked, never).unwrap();
            assert_eq!((opened.window.map(|w| w.hwnd), opened.was_open, pc.times_started()), (Some(5), true, 0), "{asked}");
            assert_eq!(opened.name.as_deref(), called, "{asked}");
        }
    }

    /// A film in a small window of its own (picture in picture), which stays on top. Windows
    /// lists it first, although nobody has used it.
    #[test]
    fn a_small_window_that_stays_on_top_is_not_the_app() {
        let film = WindowInfo { on_top: true, ..window(3, BROWSER, "Picture in picture") };
        let pc = MadeUp::new(&[app("Browser", BROWSER)], move |_| {
            (vec![film.clone(), window(1, r"C:\Letter\letter.exe", "Letter"), window(2, BROWSER, "News")], 1)
        });
        let opened = pc.open("Browser", never).unwrap();
        assert_eq!((opened.window.map(|w| w.title), opened.was_open), (Some("News".into()), true));
    }

    /// A shortcut to a web app, or to a program that shows its things in the browser, when
    /// the browser is in front already. It gets a new tab.
    #[test]
    fn what_comes_up_in_the_window_in_front_is_not_waited_for_in_vain() {
        let docs = app("Docs", r"C:\Browser\browser_proxy.exe");
        let pc = MadeUp::new(&[docs], |ms| {
            let title = if ms.is_some_and(|ms| ms >= 700) { "Docs" } else { "News" };
            (vec![window(1, BROWSER, title), window(2, r"C:\Mail\mail.exe", "Inbox")], 1)
        });
        // Early, while someone still talks, and then for the AI.
        let early = pc.open("Docs", never).unwrap();
        let took = pc.ms().unwrap();
        let _ = pc.open("Docs", never).unwrap();
        assert_eq!(early.window.map(|w| w.title), Some("Docs".into()), "after {took} ms, and {} ms by voice", pc.ms().unwrap());
        assert!(took < 5000, "{took}");
    }

    /// Someone gets a message on a page while an app is loading. Its launcher has ended.
    #[test]
    fn a_page_that_changes_its_title_is_not_the_app() {
        let up = window(2, r"C:\Slow\app-1.0\slow.exe", "Slow");
        let pc = MadeUp::new(&[app("Slow", r"C:\Slow\Update.exe")], move |ms| {
            let page = |title: &str| window(1, BROWSER, title);
            match ms {
                Some(5000..) => (vec![up.clone(), page("(1) Chat")], 2),
                Some(1000..) => (vec![page("(1) Chat")], 1),
                _ => (vec![page("Chat")], 1),
            }
        });
        assert_eq!(pc.open("Slow", never).unwrap().window.map(|w| w.title), Some("Slow".into()));
    }

    /// A game from a store. Its shortcut is an address that the store's own app opens.
    fn a_game() -> AppEntry {
        let address = "com.epicgames.launcher://apps/Racer?action=launch&silent=true";
        AppEntry::new("Racer", AppTarget::Shortcut(r"C:\Users\Me\Desktop\Racer.url".into()), Some(address.into()), Source::Desktop)
    }

    /// It takes nine seconds to load, and the store is open behind the letter.
    #[test]
    fn a_game_that_loads_is_not_the_store_it_came_from() {
        let (letter, store) = (window(1, r"C:\Letter\letter.exe", "Letter"), window(2, CLIENT, "Epic Games Launcher"));
        let racer = window(3, r"D:\Games\Racer\Binaries\racer.exe", "Racer");
        let pc = MadeUp::new(&[a_game()], move |ms| match ms {
            Some(9000..) => (vec![racer.clone(), letter.clone(), store.clone()], 3),
            _ => (vec![letter.clone(), store.clone()], 1),
        });
        let opened = pc.open("Racer", never).unwrap();
        assert_eq!(opened.window.map(|w| w.title), Some("Racer".into()), "after {:?} ms", pc.ms());
    }

    #[test]
    fn a_game_that_is_running_comes_forward() {
        let racer = window(3, r"D:\Games\Racer\Binaries\racer.exe", "Racer");
        let pc = MadeUp::new(&[a_game()], move |_| (vec![window(1, r"C:\Letter\letter.exe", "Letter"), racer.clone()], 1));
        let opened = pc.open("Racer", never).unwrap();
        assert_eq!((opened.window.map(|w| w.title), opened.was_open, pc.times_started()), (Some("Racer".into()), true, 0));
    }

    /// A folder, a channel in a chat or a song that is called the same as a game that isn't
    /// running.
    #[test]
    fn a_folder_with_the_name_of_a_game_is_not_the_game() {
        for (path, title) in [
            (r"C:\Windows\explorer.exe", "Racer"),
            (r"C:\Chat\chat.exe", "#racer - Chat"),
            (r"C:\Music\music.exe", "Someone - Racer"),
        ] {
            let (other, racer) = (window(5, path, title), window(3, r"D:\Games\Racer\Binaries\racer.exe", "Racer"));
            let pc = MadeUp::new(&[a_game(), app("Chat", r"C:\Chat\chat.exe"), app("Music", r"C:\Music\music.exe")], move |ms| match ms {
                Some(9000..) => (vec![racer.clone(), other.clone()], 3),
                _ => (vec![other.clone()], 5),
            });
            let opened = pc.open("Racer", never).unwrap();
            assert_eq!((pc.times_started(), opened.was_open, opened.window.map(|w| w.hwnd)), (1, false, Some(3)), "{title}");
        }
    }

    /// What the AI is told to choose from, it can also ask for.
    #[test]
    fn a_name_that_glide_gives_can_be_opened() {
        let steam = "steam://rungameid/292030";
        let game = AppEntry::new("The Witcher 3: Wild Hunt", AppTarget::StartMenu(steam.into()), Some(steam.into()), Source::StartMenu);
        let pc = MadeUp::new(&[game], |_| (Vec::new(), 0));
        let told = led_to(&pc, "Witcher 3", false);
        assert!(told.contains("The closest: The Witcher 3: Wild Hunt."), "{told}");
        let step = crate::validate::Step { action: "open".into(), text: Some("The Witcher 3: Wild Hunt".into()), effect: Some("none".into()), ..Default::default() };
        let checked = crate::validate::validate_steps_with_options(&mut [step], true, false);
        assert!(checked.is_ok(), "{}", checked.unwrap_err().said().english);
    }

    /// Two profiles of the browser have shortcuts of their own on the desktop. They lead to the
    /// same program, and a browser's title says nothing about which one it is. “Öppna Jobbet”, and
    /// then “och läs mejlen”: the second line ends the wait, the window comes up while the AI
    /// thinks, and then the AI asks for it again.
    #[test]
    fn a_window_that_came_up_between_two_waits_is_still_its_own() {
        let mut work = AppEntry::new("Jobbet", AppTarget::Shortcut(r"C:\Users\Me\Desktop\Jobbet.lnk".into()), Some(BROWSER.into()), Source::Desktop);
        work.one_of_several = true;
        let pc = MadeUp::new(&[work, app("Browser", BROWSER), app("Mail", r"C:\Mail\mail.exe")], move |ms| {
            let (mail, tab) = (window(1, r"C:\Mail\mail.exe", "Inbox"), window(2, BROWSER, "New tab"));
            match ms {
                Some(1200..) => (vec![tab, mail], 2),
                _ => (vec![mail], 1),
            }
        });
        assert!(pc.open("Jobbet", || pc.ms().is_some_and(|ms| ms >= 800)).unwrap().window.is_none());
        pc.rest(Duration::from_millis(2500));
        let asked = pc.ms().unwrap();
        let opened = pc.open("Jobbet", never).unwrap();
        assert_eq!(opened.window.map(|w| w.hwnd), Some(2), "after {} ms, with the window in front all the time", pc.ms().unwrap() - asked);
    }

    /// A web app with a window of its own takes a second and a half to come up. The browser is in
    /// front, with a chat that shows in its title that there is something new.
    #[test]
    fn a_chat_in_the_browser_is_not_the_web_app_that_opens() {
        let docs = app("Docs", r"C:\Browser\browser_proxy.exe");
        let pc = MadeUp::new(&[docs, app("Browser", BROWSER)], |ms| {
            let chat = |title: &str| window(1, BROWSER, title);
            match ms {
                Some(1500..) => (vec![window(3, BROWSER, "Docs"), chat("(1) Chat")], 3),
                Some(400..) => (vec![chat("(1) Chat")], 1),
                _ => (vec![chat("Chat")], 1),
            }
        });
        let opened = pc.open("Docs", never).unwrap();
        assert_eq!(opened.window.map(|w| w.title), Some("Docs".into()), "after {:?} ms, and the next keys go there", pc.ms());
    }

    /// A shortcut to a place in an app, such as a vault in Obsidian (`obsidian://open?vault=…`).
    /// The app is in use, right behind Glide's bar.
    #[test]
    fn a_shortcut_to_a_place_in_an_app_comes_up_in_that_app() {
        const NOTES: &str = r"C:\Notes\notes.exe";
        let link = "notes://open?vault=Diary";
        let diary = AppEntry::new("Diary", AppTarget::Shortcut(r"C:\Users\Me\Desktop\Diary.url".into()), Some(link.into()), Source::Desktop);
        let pc = MadeUp::new(&[diary], move |ms| {
            let title = if ms.is_some_and(|ms| ms >= 600) { "Diary - Notes" } else { "Recipes - Notes" };
            let front = if ms.is_some_and(|ms| ms >= 500) { 1 } else { 99 };
            (vec![window(1, NOTES, title), window(2, r"C:\Mail\mail.exe", "Inbox")], front)
        });
        let opened = pc.open("Diary", never).unwrap();
        assert_eq!(opened.window.map(|w| w.title), Some("Diary - Notes".into()), "after {:?} ms", pc.ms());
        assert!(pc.ms().unwrap() < 4000, "{:?}", pc.ms());
    }

    /// Someone writes “öppna Slow”, goes on in the bar with “och skriv till Anna att”, thinks for
    /// a second and a half, and goes on. The window comes up in the middle of that.
    #[test]
    fn someone_who_stops_to_think_keeps_the_keyboard() {
        const GLIDES_OWN: u64 = 99;
        let slow = app("Slow", r"C:\Slow\slow.exe");
        let (mail, up) = (window(1, r"C:\Mail\mail.exe", "Inbox"), window(2, r"C:\Slow\slow.exe", "Slow"));
        let pc = MadeUp::new(&[slow], move |ms| match ms {
            Some(2000..) => (vec![mail.clone(), up.clone()], GLIDES_OWN),
            _ => (vec![mail.clone()], GLIDES_OWN),
        });
        *pc.presses.borrow_mut() = (300..3000).step_by(150).chain((4500..6000).step_by(150)).collect();
        let pc = MadeUp { busy: 300..6000, ..pc };
        pc.open("Slow", never).unwrap();
        let brought = pc.brought.borrow().clone();
        assert!(!brought.is_empty() && brought.iter().all(|at| *at >= 5900), "put in front after {brought:?} ms, in the middle of the sentence");
    }
}
