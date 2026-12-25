//! What Windows itself knows about apps: which ones the Start menu has, how it
//! starts them, which app a window belongs to and where someone's folders are.
#![cfg(windows)]

use crate::app_index::AppTarget;
use crate::lang::Said;
use crate::said;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HWND, STILL_ACTIVE, WIN32_ERROR,
};
use windows::Win32::System::Com::{
    CoAllowSetForegroundWindow, CoCreateInstance, CoIncrementMTAUsage, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, GetProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow, PROPERTYKEY};
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, AssocQueryStringW, BHID_EnumItems, FOLDERID_AppsFolder, FOLDERID_CommonPrograms,
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Programs,
    FOLDERID_PublicDesktop, FOLDERID_Videos, IApplicationActivationManager, IEnumShellItems, IShellItem, IShellItem2,
    IVirtualDesktopManager, SHCreateItemFromParsingName, SHGetKnownFolderItem, SHGetKnownFolderPath, ShellExecuteExW,
    VirtualDesktopManager, AO_NOERRORUI, ASSOCF_NONE, ASSOCSTR, ASSOCSTR_APPID, ASSOCSTR_EXECUTABLE, KF_FLAG_DONT_VERIFY,
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SIGDN, SIGDN_NORMALDISPLAY,
    SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, PeekMessageW, MSG, PM_REMOVE, SW_SHOWNORMAL,
};

/// `System.AppUserModel.ID`
const APP_ID: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };
/// `System.Link.TargetParsingPath`
const LINK_TARGET: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25), pid: 2 };
/// `System.Link.TargetUrl`. The one above is empty for what a store starts a game with, such
/// as `steam://rungameid/292030`.
const LINK_ADDRESS: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x5cbf2787_48cf_4208_b90e_ee5e5d420294), pid: 2 };
/// `System.Link.Arguments`
const LINK_ARGUMENTS: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x436f2667_14e2_4feb_b30a_146c53b5b674), pid: 100 };

/// Ask the Windows shell something. Parts of it only work on a thread that is
/// set up for them, so they get one of their own.
fn ask_shell<T: Send>(question: impl FnOnce() -> T + Send) -> Option<T> {
    std::thread::scope(|scope| {
        let thread = scope.spawn(|| unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok().ok()?;
            let answer = question();
            CoUninitialize();
            Some(answer)
        });
        thread.join().ok().flatten()
    })
}

/// Copy a text that Windows made, and let go of it.
unsafe fn taken(text: PWSTR) -> Option<String> {
    if text.0.is_null() {
        return None;
    }
    let copy = text.to_string().ok().filter(|t| !t.is_empty());
    CoTaskMemFree(Some(text.0 as *const _));
    copy
}

unsafe fn shown_as(item: &IShellItem, what: SIGDN) -> Option<String> {
    taken(item.GetDisplayName(what).ok()?)
}

/// Where a shortcut leads.
#[derive(Debug, Clone)]
pub struct Link {
    pub to: PathBuf,
    /// It gives the program something more, such as which profile to open.
    pub has_arguments: bool,
}

unsafe fn links_to(item: &IShellItem) -> Option<Link> {
    let item = item.cast::<IShellItem2>().ok()?;
    let text = |what| item.GetString(what).ok().and_then(|text| taken(text));
    let to = text(&LINK_TARGET).or_else(|| text(&LINK_ADDRESS))?;
    let has_arguments = text(&LINK_ARGUMENTS).is_some();
    Some(Link { to: to.into(), has_arguments })
}

/// Every app in the Start menu: its name as Windows shows it, its id, and where it
/// leads if it isn't from the Store.
pub fn start_menu() -> Vec<(String, String, Option<Link>)> {
    let read = || unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DONT_VERIFY, None).ok()?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems).ok()?;
        let mut apps = Vec::new();
        loop {
            let (mut one, mut count) = ([None], 0u32);
            if items.Next(&mut one, Some(&mut count)).is_err() || count == 0 {
                break;
            }
            let Some(item) = one[0].take() else { break };
            if let (Some(name), Some(id)) =
                (shown_as(&item, SIGDN_NORMALDISPLAY), shown_as(&item, SIGDN_PARENTRELATIVEPARSING))
            {
                apps.push((name, id, links_to(&item)));
            }
        }
        Some(apps)
    };
    ask_shell(read).flatten().unwrap_or_default()
}

/// Shortcuts in the Start menu that Windows shows under another name than their
/// file has: the name it shows and the file's. Its own have files in English.
pub fn shortcut_names() -> Vec<(String, String)> {
    fn shortcuts(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
                out.push(path);
            } else if depth > 0 && path.is_dir() {
                shortcuts(&path, depth - 1, out);
            }
        }
    }
    let mut files = Vec::new();
    for root in [KnownFolder::Programs, KnownFolder::CommonPrograms].into_iter().filter_map(known_folder) {
        shortcuts(&root, 5, &mut files);
    }
    let names = |path: &PathBuf| unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let shown = shown_as(&item, SIGDN_NORMALDISPLAY)?;
        let shown = shown.strip_suffix(".lnk").unwrap_or(&shown).to_string();
        let file = path.file_stem()?.to_str()?.to_string();
        (shown != file).then_some((shown, file))
    };
    // Each one takes a while, so several are asked about at once.
    std::thread::scope(|scope| {
        let ask = |files: &[PathBuf]| ask_shell(|| files.iter().filter_map(names).collect::<Vec<_>>());
        let parts: Vec<_> = files.chunks(files.len().div_ceil(4).max(1)).map(|part| scope.spawn(move || ask(part))).collect();
        parts.into_iter().filter_map(|part| part.join().ok().flatten()).flatten().collect()
    })
}

/// Where a shortcut in a folder leads.
pub fn shortcut_target(shortcut: &Path) -> Option<Link> {
    let path = HSTRING::from(shortcut.as_os_str());
    ask_shell(|| unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&path, None).ok()?;
        links_to(&item)
    })
    .flatten()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownFolder {
    Desktop,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
    PublicDesktop,
    Programs,
    CommonPrograms,
}

/// Where a folder is. OneDrive and the person may have moved it.
pub fn known_folder(which: KnownFolder) -> Option<PathBuf> {
    let id = match which {
        KnownFolder::Desktop => &FOLDERID_Desktop,
        KnownFolder::Documents => &FOLDERID_Documents,
        KnownFolder::Downloads => &FOLDERID_Downloads,
        KnownFolder::Music => &FOLDERID_Music,
        KnownFolder::Pictures => &FOLDERID_Pictures,
        KnownFolder::Videos => &FOLDERID_Videos,
        KnownFolder::PublicDesktop => &FOLDERID_PublicDesktop,
        KnownFolder::Programs => &FOLDERID_Programs,
        KnownFolder::CommonPrograms => &FOLDERID_CommonPrograms,
    };
    unsafe { taken(SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).ok()?) }.map(PathBuf::from)
}

/// A program or a console that comes with Windows.
pub fn windows_file(name: &str) -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()));
    [root.join("System32").join(name), root.join(name)].into_iter().find(|path| path.is_file())
}

/// What Windows opens a kind of address with: the app's id and its program file.
pub fn default_app(for_address: &str) -> (Option<String>, Option<PathBuf>) {
    let ask = |what: ASSOCSTR| unsafe {
        let (kind, mut text, mut len) = (HSTRING::from(for_address), [0u16; 1024], 1024u32);
        AssocQueryStringW(ASSOCF_NONE, what, &kind, PCWSTR::null(), PWSTR(text.as_mut_ptr()), &mut len).ok().ok()?;
        let end = text.iter().position(|&c| c == 0)?;
        Some(String::from_utf16_lossy(&text[..end])).filter(|t| !t.is_empty())
    };
    let exe = ask(ASSOCSTR_EXECUTABLE).map(PathBuf::from);
    // Windows' own way to ask which app it should be. Then none is chosen.
    let asks = |exe: &PathBuf| {
        let name = exe.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        matches!(name.as_str(), "openwith.exe" | "launchwinapp.exe")
    };
    (ask(ASSOCSTR_APPID), exe.filter(|exe| !asks(exe)))
}

/// What came of starting something: its process, when Windows tells. It may hand
/// over to another one at once.
type Started = Result<Option<u32>, Said>;

/// Something that is being started. It can take long, since Windows may ask the
/// person for permission first.
pub struct Starting(mpsc::Receiver<Started>);

impl Starting {
    fn begin(start: impl FnOnce() -> Started + Send + 'static) -> Self {
        let (tell, told) = mpsc::channel();
        // Glide has the last input now, so it may let the new app come to the front.
        crate::system::pass_on_front();
        std::thread::spawn(move || unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_err() {
                return;
            }
            let _ = tell.send(start());
            // Windows may still be passing the request on, with messages to this thread.
            let until = Instant::now() + Duration::from_secs(2);
            let mut msg = MSG::default();
            while Instant::now() < until {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            CoUninitialize();
        });
        Self(told)
    }

    /// One that a test decides the outcome of.
    #[cfg(test)]
    pub fn pretended() -> (mpsc::Sender<Started>, Self) {
        let (tell, told) = mpsc::channel();
        (tell, Self(told))
    }

    /// What came of it, if that is known before `patience` is over.
    pub fn done(&self, patience: Duration) -> Option<Started> {
        match self.0.recv_timeout(patience) {
            Ok(started) => Some(started),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => Some(Err(why_not(WIN32_ERROR(0)))),
        }
    }
}

/// Start an app the way the Start menu does.
pub fn start(target: &AppTarget) -> Starting {
    let target = target.clone();
    Starting::begin(move || match &target {
        AppTarget::StartMenu(id) => {
            let from_store = if id.contains('!') { activate(id) } else { None };
            from_store.map_or_else(|| shell_execute(&format!(r"shell:AppsFolder\{id}"), None), |process| Ok(Some(process)))
        }
        AppTarget::Shortcut(path) => shell_execute(&path.to_string_lossy(), None),
        // Many programs look for their files where they are themselves.
        AppTarget::Exe(path) => shell_execute(&path.to_string_lossy(), path.parent()),
    })
}

/// Start an app from the Store. Returns the process that shows it.
fn activate(id: &str) -> Option<u32> {
    unsafe {
        // Only this kind can be allowed to put the app in front.
        let starter: IApplicationActivationManager =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER).ok()?;
        let _ = CoAllowSetForegroundWindow(&starter, None);
        starter.ActivateApplication(&HSTRING::from(id), None, AO_NOERRORUI).ok().filter(|process| *process != 0)
    }
}

/// Let Windows open a folder, a web page or one of its own addresses. Never call
/// this with text from an AI or the screen, apart from what `web_address` has let
/// through and, with Allow everything, a whole path to something that is there or an
/// address that some program has. It gets no arguments.
pub fn open_with_windows(what: &str) -> Starting {
    let what = what.to_string();
    Starting::begin(move || shell_execute(&what, None))
}

fn shell_execute(what: &str, folder: Option<&Path>) -> Started {
    let (what, folder) = (HSTRING::from(what), folder.map(|f| HSTRING::from(f.as_os_str())));
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // Windows' own message about an error would only be in the way.
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            // Otherwise a question about permission may only blink in the taskbar.
            hwnd: GetForegroundWindow(),
            lpFile: PCWSTR(what.as_ptr()),
            lpDirectory: folder.as_ref().map_or(PCWSTR::null(), |f| PCWSTR(f.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut info).map_err(|e| why_not(WIN32_ERROR(e.code().0 as u32 & 0xffff)))?;
        if info.hProcess.is_invalid() {
            return Ok(None);
        }
        let process = GetProcessId(info.hProcess);
        let _ = CloseHandle(info.hProcess);
        Ok(Some(process).filter(|p| *p != 0))
    }
}

fn why_not(error: WIN32_ERROR) -> Said {
    match error {
        ERROR_CANCELLED => said!("Windows asked for permission and didn’t get it.", "Windows bad om lov och fick det inte."),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => said!(
            "It’s not there any more. It may have been moved or uninstalled.",
            "Det finns inte kvar. Det kan ha flyttats eller avinstallerats."
        ),
        WIN32_ERROR(0) => said!("Windows couldn’t open it.", "Windows kunde inte öppna det."),
        WIN32_ERROR(code) => said!("Windows couldn’t open it (error {code}).", "Windows kunde inte öppna det (fel {code})."),
    }
}

/// The id of the app that a window says it belongs to. Most apps leave it out.
pub fn window_app_id(hwnd: u64) -> Option<String> {
    // Windows only tells this in a process that uses COM, and otherwise says nothing.
    static COM: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    COM.get_or_init(|| {
        let _ = unsafe { CoIncrementMTAUsage() };
    });
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(HWND(hwnd as usize as *mut _)).ok()?;
        let id = store.GetValue(&APP_ID).ok()?.to_string();
        (!id.is_empty()).then_some(id)
    }
}

/// Those of the windows that are on another virtual desktop than the one that shows.
pub fn on_another_desktop(windows: Vec<u64>) -> Vec<u64> {
    let ask = || unsafe {
        let desktops: IVirtualDesktopManager = CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_INPROC_SERVER).ok()?;
        let elsewhere = |hwnd: &u64| desktops.IsWindowOnCurrentVirtualDesktop(HWND(*hwnd as usize as *mut _)).is_ok_and(|here| !here.as_bool());
        Some(windows.into_iter().filter(elsewhere).collect())
    };
    ask_shell(ask).flatten().unwrap_or_default()
}

/// Whether a process that was started is still there.
pub fn is_running(pid: u32) -> bool {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let told = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        told.is_ok() && code == STILL_ACTIVE.0 as u32
    }
}

/// The id of the app from the Store that a process belongs to.
pub fn process_app_id(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let (mut text, mut len) = ([0u16; 512], 512u32);
        let error = GetApplicationUserModelId(process, &mut len, text.as_mut_ptr());
        CloseHandle(process);
        (error == 0 && len > 1).then(|| String::from_utf16_lossy(&text[..len as usize - 1]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads only. Every Windows has these.
    #[test]
    fn the_start_menu_and_the_folders_can_be_read() {
        let apps = start_menu();
        assert!(apps.len() > 5, "{} apps", apps.len());
        assert!(apps.iter().all(|(name, id, _)| !name.is_empty() && !id.is_empty()));
        assert!(apps.iter().any(|(_, _, link)| link.as_ref().is_some_and(|link| link.to.is_file())));
        let documents = known_folder(KnownFolder::Documents).unwrap();
        assert!(documents.is_absolute(), "{documents:?}");
    }

    #[test]
    fn the_id_of_a_window_can_be_read_on_any_thread() {
        // Every Windows has a desktop and a taskbar, and most have apps with an id.
        let windows = crate::system::list_windows(0);
        let ids = |windows: &[crate::system::WindowInfo]| windows.iter().map(|w| w.app_id()).collect::<Vec<_>>();
        let here = ids(&windows);
        let there = std::thread::spawn(move || ids(&windows)).join().unwrap();
        assert_eq!(here, there);
    }

    #[test]
    fn a_process_that_has_ended_is_not_running() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut ended = std::process::Command::new("cmd").args(["/c", "exit"]).creation_flags(CREATE_NO_WINDOW).spawn().unwrap();
        ended.wait().unwrap();
        // It can be asked about for as long as someone holds on to it.
        assert!(!is_running(ended.id()) && !is_running(0));
        assert!(is_running(std::process::id()));
    }

    #[test]
    fn what_is_not_there_is_told_and_not_shown_in_a_window() {
        let missing = AppTarget::Exe(PathBuf::from(r"C:\Glide test\not here.exe"));
        let why = start(&missing).done(Duration::from_secs(5)).unwrap().unwrap_err();
        assert!(why.english.contains("not there any more"), "{why:?}");
    }
}
