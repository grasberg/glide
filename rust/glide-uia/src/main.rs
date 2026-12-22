// Native Windows UI Automation helper binary (glide-uia.exe).
// Replaces the PowerShell + inline C# Add-Type helper in app/controls/windows.js
// with direct Win32 COM IUIAutomation calls, cutting cold start from ~1.5s to ~15ms
// while preserving the exact stdin/stdout JSON-lines protocol and security invariants.
#![cfg(windows)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, BufRead, Write};
use std::mem::size_of;
use std::time::Instant;

use windows::core::{Interface, BSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, BOOL, FILETIME, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::{VT_BOOL, VT_I4};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker,
    PropertyConditionFlags, PropertyConditionFlags_IgnoreCase, PropertyConditionFlags_MatchSubstring,
    TreeScope_Descendants,
    UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId, UIA_DataItemControlTypeId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_HeaderItemControlTypeId,
    UIA_ListItemControlTypeId, UIA_NamePropertyId, UIA_SplitButtonControlTypeId,
    UIA_TreeItemControlTypeId, UIA_CONTROLTYPE_ID,
    UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_HyperlinkControlTypeId,
    UIA_ImageControlTypeId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_IsTogglePatternAvailablePropertyId,
    UIA_MenuItemControlTypeId, UIA_ProcessIdPropertyId, UIA_RadioButtonControlTypeId,
    UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId, UIA_SpinnerControlTypeId,
    UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TogglePatternId,
    UIA_ToggleToggleStatePropertyId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, WindowFromPoint, GA_ROOT,
};

#[derive(Deserialize)]
struct PointReq {
    x: i32,
    y: i32,
}

#[derive(Deserialize)]
struct Request {
    #[serde(default)]
    follow: bool,
    #[serde(default)]
    id: Option<serde_json::Value>,
    #[serde(rename = "self", default)]
    self_pid: u32,
    #[serde(default)]
    named: bool,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    x: i32,
    #[serde(default)]
    y: i32,
    #[serde(default)]
    at: Option<PointReq>,
    #[serde(default)]
    press: bool,
    #[serde(default)]
    invoke: bool,
    #[serde(default)]
    target_id: Option<String>,
    /// Look for the thing with these words on it, near (x, y).
    #[serde(default)]
    find: Option<String>,
    /// How many pixels away it may be.
    #[serde(default)]
    reach: f64,
    /// Nobody said where it is. Then it's found only if there is one of it.
    #[serde(default)]
    anywhere: bool,
}

#[derive(Serialize, Clone, PartialEq)]
struct ControlInfo {
    id: String,
    role: String,
    name: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    state: Option<bool>,
}

#[derive(Serialize, Clone)]
struct Place {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Place {
    fn from_rect(r: RECT) -> Option<Self> {
        let w = (r.right - r.left) as f64;
        let h = (r.bottom - r.top) as f64;
        if w < 1.0 || h < 1.0 {
            return None;
        }
        Some(Self {
            id: None,
            x: r.left as f64,
            y: r.top as f64,
            width: w,
            height: h,
        })
    }

    fn from_window_rect(r: RECT) -> Self {
        Self {
            id: None,
            x: r.left as f64,
            y: r.top as f64,
            width: (r.right - r.left) as f64,
            height: (r.bottom - r.top) as f64,
        }
    }
}

#[derive(Serialize)]
struct FocusInfo {
    window: String,
    frame: Option<Place>,
    field: Option<Place>,
    outer: Option<Place>,
    visible: Option<Place>,
}

#[derive(Serialize)]
struct ViewOutput {
    window: String,
    controls: Vec<ControlInfo>,
    truncated: bool,
    #[serde(rename = "pointerOnly")]
    pointer_only: bool,
}

#[derive(Serialize)]
struct FollowReply {
    id: Option<serde_json::Value>,
    focus: Option<FocusInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    view: Option<ViewOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    invoked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    found: Option<Found>,
}

/// Where to click, and the thing itself, in pixels.
#[derive(Serialize)]
struct Found {
    name: String,
    x: i32,
    y: i32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

/// Something on the screen with the words in its name.
struct Named {
    name: String,
    clickable: bool,
    rect: RECT,
}

/// The same words, however they are spaced, and without the dots after them.
fn plain(name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    name.trim_end_matches(['…', '.', ':']).trim_end().to_string()
}

fn holds(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Which of them someone means by `words` when they point at (x, y). The best
/// comes first. The words count more than a small miss, but nothing further
/// away than `reach` counts at all.
fn meant(found: &[Named], words: &str, x: i32, y: i32, reach: f64) -> Vec<usize> {
    let words = plain(words);
    let mut ranked: Vec<(f64, i64, usize)> = found
        .iter()
        .enumerate()
        .filter_map(|(i, thing)| {
            let (r, name) = (&thing.rect, plain(&thing.name));
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            if w < 1 || h < 1 || words.is_empty() {
                return None;
            }
            let dx = (r.left - x).max(x - r.right + 1).max(0) as f64;
            let dy = (r.top - y).max(y - r.bottom + 1).max(0) as f64;
            let away = dx.hypot(dy);
            let unlike = if name == words {
                0.0
            } else if !thing.clickable {
                // Such as a whole paragraph with the words somewhere in it.
                return None;
            } else if name.starts_with(&words) {
                reach * 0.25
            } else if name.contains(&words) {
                reach * 0.5
            } else {
                return None;
            };
            let kind = if thing.clickable { 0.0 } else { reach * 0.25 };
            (away <= reach).then_some((away + unlike + kind, w as i64 * h as i64, i))
        })
        .collect();
    ranked.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    ranked.into_iter().map(|(.., i)| i).collect()
}

/// The only one that `words` can mean when nobody has said where it is. With
/// two equally good ones it could be the wrong one, so then it's none of them.
fn the_only_one(found: &[Named], words: &str) -> Option<usize> {
    let words = plain(words);
    let fits = |level: usize, thing: &Named| {
        let name = plain(&thing.name);
        let visible = thing.rect.right > thing.rect.left && thing.rect.bottom > thing.rect.top;
        visible
            && !words.is_empty()
            && match level {
                0 => thing.clickable && name == words,
                1 => name == words,
                2 => thing.clickable && name.starts_with(&words),
                _ => thing.clickable && name.contains(&words),
            }
    };
    let level = (0..4).find(|level| found.iter().any(|thing| fits(*level, thing)))?;
    let mut fitting = (0..found.len()).filter(|i| fits(level, &found[*i]));
    let first = fitting.next();
    if fitting.next().is_some() { None } else { first }
}

fn is_clickable(ct: UIA_CONTROLTYPE_ID) -> bool {
    [
        UIA_ButtonControlTypeId,
        UIA_HyperlinkControlTypeId,
        UIA_CheckBoxControlTypeId,
        UIA_TabItemControlTypeId,
        UIA_RadioButtonControlTypeId,
        UIA_MenuItemControlTypeId,
        UIA_EditControlTypeId,
        UIA_ComboBoxControlTypeId,
        UIA_ListItemControlTypeId,
        UIA_TreeItemControlTypeId,
        UIA_DataItemControlTypeId,
        UIA_HeaderItemControlTypeId,
        UIA_SplitButtonControlTypeId,
    ]
    .contains(&ct)
}

fn owner_of(window: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

/// The windows to look in: the one pointed at, then the other windows of the app
/// in front, such as an open menu, and the app itself.
fn windows_to_search(self_pid: u32, at: Option<POINT>) -> Vec<HWND> {
    unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
        let list = &mut *(list.0 as *mut Vec<HWND>);
        if IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() {
            list.push(window);
        }
        true.into()
    }
    let mut out: Vec<HWND> = Vec::new();
    unsafe {
        let pointed = at.map(|at| GetAncestor(WindowFromPoint(at), GA_ROOT));
        let front = GetForegroundWindow();
        let app = owner_of(front);
        let mut all: Vec<HWND> = Vec::new();
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<HWND> as isize));
        let same_app = all.into_iter().filter(|w| app != 0 && owner_of(*w) == app).take(4);
        for window in pointed.into_iter().chain(same_app).chain([front]) {
            let pid = owner_of(window);
            if !window.0.is_null() && pid != 0 && pid != self_pid && !out.contains(&window) {
                out.push(window);
            }
        }
    }
    out
}

/// Find the thing with `words` on it near (x, y), so a click lands on it and not
/// beside it. A field for a password is never looked at.
fn find_named(uia: &IUIAutomation, self_pid: u32, words: &str, at: Option<POINT>, reach: f64) -> Option<Found> {
    let words = words.trim();
    if self_pid == 0 || words.is_empty() {
        return None;
    }
    let began = Instant::now();
    unsafe {
        if SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).0.is_null() {
            return None;
        }
        let like = PropertyConditionFlags(
            PropertyConditionFlags_IgnoreCase.0 | PropertyConditionFlags_MatchSubstring.0,
        );
        let named = uia
            .CreatePropertyConditionEx(UIA_NamePropertyId, &VARIANT::from(BSTR::from(words)), like)
            .ok()?;
        let shown = uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false)).ok()?;
        let open = uia.CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(false)).ok()?;
        let wanted = uia.CreateAndCondition(&named, &uia.CreateAndCondition(&shown, &open).ok()?).ok()?;
        let cache = uia.CreateCacheRequest().ok()?;
        for property in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_BoundingRectanglePropertyId] {
            cache.AddProperty(property).ok()?;
        }
        let walker = uia.ControlViewWalker().ok()?;
        // Someone who points at a text box and says what stands beside it means the box.
        let in_a_field = at
            .and_then(|at| uia.ElementFromPoint(at).and_then(|el| el.CurrentControlType()).ok())
            .is_some_and(|ct| ct == UIA_EditControlTypeId || ct == UIA_ComboBoxControlTypeId);

        for window in windows_to_search(self_pid, at) {
            if began.elapsed().as_millis() > 800 {
                return None;
            }
            let Ok(list) = uia
                .ElementFromHandle(window)
                .and_then(|root| root.FindAllBuildCache(TreeScope_Descendants, &wanted, &cache))
            else {
                continue;
            };
            let mut elements = Vec::new();
            let mut things = Vec::new();
            for i in 0..list.Length().unwrap_or(0).min(300) {
                let Ok(el) = list.GetElement(i) else { continue };
                let (Ok(name), Ok(ct), Ok(rect)) =
                    (el.CachedName(), el.CachedControlType(), el.CachedBoundingRectangle())
                else {
                    continue;
                };
                let clickable = is_clickable(ct);
                if ct == UIA_DocumentControlTypeId || ct == UIA_WindowControlTypeId || (in_a_field && !clickable) {
                    continue;
                }
                things.push(Named { name: name.to_string(), clickable, rect });
                elements.push(el);
            }
            let ranked = match at {
                Some(at) => meant(&things, words, at.x, at.y, reach),
                None => the_only_one(&things, words).into_iter().collect(),
            };
            for i in ranked.into_iter().take(4) {
                let (thing, el) = (&things[i], &elements[i]);
                let r = thing.rect;
                let found = |p: POINT| {
                    let (width, height) = (r.right - r.left, r.bottom - r.top);
                    Some(Found { name: thing.name.clone(), x: p.x, y: p.y, left: r.left, top: r.top, width, height })
                };
                if let Some(at) = at.filter(|at| holds(&r, at.x, at.y)) {
                    return found(at);
                }
                let mut place = POINT::default();
                // A link that goes on over two lines has nothing in its middle.
                if !el.GetClickablePoint(&mut place).is_ok_and(|ok| ok.as_bool())
                    || !holds(&thing.rect, place.x, place.y)
                {
                    place = POINT {
                        x: (thing.rect.left + thing.rect.right) / 2,
                        y: (thing.rect.top + thing.rect.bottom) / 2,
                    };
                }
                if can_be_reached(uia, &walker, el, window, place, self_pid) {
                    return found(place);
                }
            }
        }
    }
    None
}

/// Nothing covers it there. Glide's own windows let its clicks through.
unsafe fn can_be_reached(
    uia: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    el: &IUIAutomationElement,
    window: HWND,
    at: POINT,
    self_pid: u32,
) -> bool {
    let top = GetAncestor(WindowFromPoint(at), GA_ROOT);
    if owner_of(top) == self_pid {
        return true;
    }
    if top != window {
        return false;
    }
    let Ok(hit) = uia.ElementFromPoint(at) else {
        return false;
    };
    let above = |from: &IUIAutomationElement, wanted: &IUIAutomationElement| {
        let mut cur = Some(from.clone());
        for _ in 0..8 {
            let Some(node) = cur else { return false };
            if compare_elements(uia, &node, wanted) {
                return true;
            }
            cur = walker.GetParentElement(&node).ok();
        }
        false
    };
    // The text on a button, or the button around a text.
    above(&hit, el) || above(el, &hit)
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

fn process_start_ticks(pid: u32) -> Option<u64> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut create = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = GetProcessTimes(h, &mut create, &mut exit, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        Some(((create.dwHighDateTime as u64) << 32) | (create.dwLowDateTime as u64))
    }
}

fn runtime_id_identity(element: &IUIAutomationElement, prefix: &str) -> Option<String> {
    unsafe {
        let sa = element.GetRuntimeId().ok()?;
        if sa.is_null() {
            return None;
        }
        let lb = SafeArrayGetLBound(sa, 1).ok();
        let ub = SafeArrayGetUBound(sa, 1).ok();
        let mut result = None;
        if let (Some(l), Some(u)) = (lb, ub) {
            if u >= l {
                let len = (u - l + 1) as usize;
                let mut ptr = std::ptr::null_mut();
                if SafeArrayAccessData(sa, &mut ptr).is_ok() && !ptr.is_null() {
                    let slice = std::slice::from_raw_parts(ptr as *const i32, len);
                    let mut buf = String::with_capacity(prefix.len() + 1 + len * 6);
                    buf.push_str(prefix);
                    buf.push(':');
                    for (i, v) in slice.iter().enumerate() {
                        if i > 0 {
                            buf.push('.');
                        }
                        buf.push_str(&v.to_string());
                    }
                    result = Some(sha256_hex(&buf));
                    let _ = SafeArrayUnaccessData(sa);
                }
            }
        }
        let _ = SafeArrayDestroy(sa);
        result
    }
}

fn compare_elements(uia: &IUIAutomation, a: &IUIAutomationElement, b: &IUIAutomationElement) -> bool {
    unsafe { uia.CompareElements(a, b).map(|v| v.as_bool()).unwrap_or(false) }
}

fn variant_i32(v: &VARIANT) -> Option<i32> {
    unsafe {
        if v.as_raw().Anonymous.Anonymous.vt == VT_I4.0 {
            Some(v.as_raw().Anonymous.Anonymous.Anonymous.lVal)
        } else {
            None
        }
    }
}

fn variant_bool(v: &VARIANT) -> Option<bool> {
    unsafe {
        if v.as_raw().Anonymous.Anonymous.vt == VT_BOOL.0 {
            Some(v.as_raw().Anonymous.Anonymous.Anonymous.boolVal != 0)
        } else {
            None
        }
    }
}

struct ActiveWindow<'a> {
    uia: &'a IUIAutomation,
    walker: Option<IUIAutomationTreeWalker>,
    cache: Option<IUIAutomationCacheRequest>,
    handle: HWND,
    anchor: Option<POINT>,
    owner: u32,
    self_pid: u32,
    root: IUIAutomationElement,
    window: String,
    controls: Vec<ControlInfo>,
    truncated: bool,
    pointer_only: bool,
    timer: Instant,
    remaining: i32,
    target: Option<IUIAutomationElement>,
}

impl<'a> ActiveWindow<'a> {
    fn new(uia: &'a IUIAutomation, self_pid: u32, anchor: Option<POINT>) -> Option<Self> {
        Self::new_inner(uia, self_pid, anchor, true)
    }

    fn new_inner(
        uia: &'a IUIAutomation,
        self_pid: u32,
        anchor: Option<POINT>,
        with_cache: bool,
    ) -> Option<Self> {
        unsafe {
            let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if prev.0.is_null() {
                return None;
            }
            let handle = match anchor {
                Some(pt) => GetAncestor(WindowFromPoint(pt), GA_ROOT),
                None => GetForegroundWindow(),
            };
            if handle.0.is_null() {
                return None;
            }
            let mut owner: u32 = 0;
            GetWindowThreadProcessId(handle, Some(&mut owner));
            if self_pid == 0 || owner == self_pid || owner == 0 {
                return None;
            }
            if !Self::is_active_raw(handle, owner, anchor) {
                return None;
            }
            let root = uia.ElementFromHandle(handle).ok()?;
            let root_pid = root.CurrentProcessId().ok()?;
            let is_pw = root.CurrentIsPassword().ok()?.as_bool();
            let is_off = root.CurrentIsOffscreen().ok()?.as_bool();
            if root_pid == self_pid as i32 || is_pw || is_off {
                return None;
            }
            let ticks = process_start_ticks(owner)?;
            let prefix = format!("{}:{}:{}", owner, ticks, handle.0 as isize);
            let window = runtime_id_identity(&root, &prefix)?;

            let (walker, cache) = if with_cache {
                let w = uia.ControlViewWalker().ok()?;
                let c = uia.CreateCacheRequest().ok()?;
                c.AddProperty(UIA_ControlTypePropertyId).ok()?;
                c.AddProperty(UIA_ProcessIdPropertyId).ok()?;
                c.AddProperty(UIA_IsPasswordPropertyId).ok()?;
                c.AddProperty(UIA_IsOffscreenPropertyId).ok()?;
                c.AddProperty(UIA_IsEnabledPropertyId).ok()?;
                c.AddProperty(UIA_BoundingRectanglePropertyId).ok()?;
                c.AddProperty(UIA_IsTogglePatternAvailablePropertyId).ok()?;
                (Some(w), Some(c))
            } else {
                (None, None)
            };

            Some(Self {
                uia,
                walker,
                cache,
                handle,
                anchor,
                owner,
                self_pid,
                root,
                window,
                controls: Vec::new(),
                truncated: false,
                pointer_only: false,
                timer: Instant::now(),
                remaining: 512,
                target: None,
            })
        }
    }

    fn is_active_raw(handle: HWND, owner: u32, anchor: Option<POINT>) -> bool {
        unsafe {
            let front = GetForegroundWindow();
            let visible = match anchor {
                Some(pt) => {
                    !front.0.is_null()
                        && front != handle
                        && GetAncestor(WindowFromPoint(pt), GA_ROOT) == handle
                }
                None => front == handle,
            };
            let mut pid = 0u32;
            !handle.0.is_null()
                && visible
                && GetWindowThreadProcessId(handle, Some(&mut pid)) != 0
                && pid == owner
                && IsWindowVisible(handle).as_bool()
                && IsWindowEnabled(handle).as_bool()
                && !IsIconic(handle).as_bool()
        }
    }

    fn active(&self) -> bool {
        Self::is_active_raw(self.handle, self.owner, self.anchor)
    }

    fn owned_by(&self, element: &IUIAutomationElement) -> bool {
        unsafe {
            let walker = match self.walker.as_ref() {
                Some(w) => w.clone(),
                None => match self.uia.ControlViewWalker() {
                    Ok(w) => w,
                    Err(_) => return false,
                },
            };
            let mut cur = Some(element.clone());
            for _ in 0..64 {
                let Some(node) = cur else {
                    break;
                };
                if let Ok(hwnd) = node.CurrentNativeWindowHandle() {
                    if !hwnd.0.is_null() {
                        return GetAncestor(hwnd, GA_ROOT) == self.handle;
                    }
                }
                if compare_elements(self.uia, &node, &self.root) {
                    return true;
                }
                cur = walker.GetParentElement(&node).ok();
            }
            false
        }
    }

    fn focus(uia: &'a IUIAutomation, self_pid: u32) -> Option<FocusInfo> {
        let view = Self::new_inner(uia, self_pid, None, false)?;
        unsafe {
            let root_rect = view.root.CurrentBoundingRectangle().ok()?;
            let mut info = FocusInfo {
                window: view.window.clone(),
                frame: Place::from_rect(root_rect),
                field: None,
                outer: None,
                visible: None,
            };

            let mut outer = RECT::default();
            let mut visible = RECT::default();
            let mut vis_rect: Option<RECT> = None;
            if GetWindowRect(view.handle, &mut outer).is_ok()
                && DwmGetWindowAttribute(
                    view.handle,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    &mut visible as *mut RECT as *mut _,
                    size_of::<RECT>() as u32,
                )
                .is_ok()
            {
                info.outer = Some(Place::from_window_rect(outer));
                info.visible = Some(Place::from_window_rect(visible));
                if visible.right > visible.left && visible.bottom > visible.top {
                    vis_rect = Some(visible);
                }
            }

            if let Ok(element) = uia.GetFocusedElement() {
                let pid_ok = element
                    .CurrentProcessId()
                    .map(|p| p != self_pid as i32)
                    .unwrap_or(false);
                let has_focus = element
                    .CurrentHasKeyboardFocus()
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                if pid_ok && has_focus && !compare_elements(uia, &element, &view.root) {
                    if let Ok(mut rect) = element.CurrentBoundingRectangle() {
                        if rect.right - rect.left >= 1 && rect.bottom - rect.top >= 1 {
                            if let Some(vr) = vis_rect {
                                if (rect.left < vr.left
                                    || rect.top < vr.top
                                    || rect.right > vr.right
                                    || rect.bottom > vr.bottom)
                                    && view.owned_by(&element)
                                {
                                    rect.left = rect.left.max(vr.left);
                                    rect.top = rect.top.max(vr.top);
                                    rect.right = rect.right.min(vr.right);
                                    rect.bottom = rect.bottom.min(vr.bottom);
                                }
                            }
                            if let Some(mut field) = Place::from_rect(rect) {
                                if let Some(fid) = runtime_id_identity(&element, &view.window) {
                                    field.id = Some(fid);
                                    info.field = Some(field);
                                }
                            }
                        }
                    }
                }
            }

            if view.active() {
                Some(info)
            } else {
                None
            }
        }
    }

    fn allowed(&self, el: &IUIAutomationElement) -> bool {
        unsafe {
            let pid = el.CachedProcessId().unwrap_or(0);
            if pid <= 0 || pid == self.self_pid as i32 {
                return false;
            }
            if !el.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false) {
                return false;
            }
            if el.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(true) {
                return false;
            }
            if el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(true) {
                return false;
            }
            let ct = match el.CachedControlType() {
                Ok(v) => v,
                Err(_) => return false,
            };
            ct != UIA_EditControlTypeId
                && ct != UIA_ComboBoxControlTypeId
                && ct != UIA_SpinnerControlTypeId
                && ct != UIA_WindowControlTypeId
        }
    }

    fn role_name(ct: windows::Win32::UI::Accessibility::UIA_CONTROLTYPE_ID) -> Option<&'static str> {
        if ct == UIA_ButtonControlTypeId {
            Some("button")
        } else if ct == UIA_HyperlinkControlTypeId {
            Some("link")
        } else if ct == UIA_CheckBoxControlTypeId {
            Some("checkbox")
        } else if ct == UIA_TabItemControlTypeId {
            Some("tab")
        } else if ct == UIA_RadioButtonControlTypeId {
            Some("radio")
        } else if ct == UIA_MenuItemControlTypeId {
            Some("menuitem")
        } else {
            None
        }
    }

    fn hit(
        &self,
        x: i32,
        y: i32,
        expected: Option<&IUIAutomationElement>,
    ) -> Option<IUIAutomationElement> {
        unsafe {
            let pt = POINT { x, y };
            let hwnd = WindowFromPoint(pt);
            if hwnd.0.is_null() || GetAncestor(hwnd, GA_ROOT) != self.handle {
                return None;
            }
            let mut cur = self.uia.ElementFromPoint(pt).ok();
            for _ in 0..4 {
                let Some(el) = cur else {
                    break;
                };
                if let Some(exp) = expected {
                    if compare_elements(self.uia, &el, exp) {
                        return Some(el);
                    }
                }
                let ct = el.CurrentControlType().ok()?;
                if ct != UIA_TextControlTypeId && ct != UIA_ImageControlTypeId {
                    return Some(el);
                }
                cur = self.walker.as_ref()?.GetParentElement(&el).ok();
            }
            None
        }
    }

    fn state(el: &IUIAutomationElement, role: &str) -> Option<bool> {
        unsafe {
            match role {
                "checkbox" | "switch" => {
                    let v = el
                        .GetCurrentPropertyValueEx(UIA_ToggleToggleStatePropertyId, true)
                        .ok()?;
                    match variant_i32(&v) {
                        Some(1) => Some(true),  // ToggleState_On
                        Some(0) => Some(false), // ToggleState_Off
                        _ => None,
                    }
                }
                "radio" | "tab" => {
                    let v = el
                        .GetCurrentPropertyValueEx(UIA_SelectionItemIsSelectedPropertyId, true)
                        .ok()?;
                    variant_bool(&v)
                }
                "menuitem" => {
                    let v = el
                        .GetCurrentPropertyValueEx(
                            UIA_ExpandCollapseExpandCollapseStatePropertyId,
                            true,
                        )
                        .ok()?;
                    match variant_i32(&v) {
                        Some(1) => Some(true),  // ExpandCollapseState_Expanded
                        Some(0) => Some(false), // ExpandCollapseState_Collapsed
                        _ => None,
                    }
                }
                _ => None,
            }
        }
    }

    fn read(&self, el: &IUIAutomationElement) -> Option<ControlInfo> {
        unsafe {
            let ct = el.CachedControlType().ok()?;
            let mut role = Self::role_name(ct)?;
            let rect = el.CachedBoundingRectangle().ok()?;
            let w = (rect.right - rect.left) as f64;
            let h = (rect.bottom - rect.top) as f64;
            if w < 1.0 || h < 1.0 {
                return None;
            }
            let cx = ((rect.left as f64) + w / 2.0).floor() as i32;
            let cy = ((rect.top as f64) + h / 2.0).floor() as i32;
            let hit = self.hit(cx, cy, Some(el))?;
            if !compare_elements(self.uia, el, &hit) {
                return None;
            }
            if role == "button" {
                if let Ok(v) = el.GetCachedPropertyValue(UIA_IsTogglePatternAvailablePropertyId) {
                    if variant_bool(&v) == Some(true) {
                        role = "switch";
                    }
                }
            }
            // Never cache Name across the tree or inspect text/value patterns.
            let name = el.CurrentName().ok()?.to_string();
            if name.trim().is_empty() || name.encode_utf16().count() > 96 {
                return None;
            }
            let pid = el.CachedProcessId().ok()?;
            let id = runtime_id_identity(el, &pid.to_string())?;
            let state = Self::state(el, role);
            Some(ControlInfo {
                id,
                role: role.to_string(),
                name,
                x: rect.left as f64,
                y: rect.top as f64,
                width: w,
                height: h,
                state,
            })
        }
    }

    fn done(&mut self, named: bool) -> bool {
        let elapsed = self.timer.elapsed().as_millis();
        if self.remaining <= 0
            || elapsed >= if named { 3000 } else { 600 }
            || (!named && self.controls.len() >= 96)
        {
            self.truncated = true;
        }
        self.truncated
    }

    fn walk(&mut self, named: bool) {
        let root = self.root.clone();
        self.visit(&root, 0, named);
    }

    fn visit(&mut self, parent: &IUIAutomationElement, depth: i32, named: bool) {
        if self.done(named) || (!named && depth >= 32) {
            return;
        }
        let (Some(walker), Some(cache)) = (self.walker.clone(), self.cache.clone()) else {
            return;
        };
        let mut node = unsafe {
            walker
                .GetFirstChildElementBuildCache(parent, &cache)
                .ok()
        };
        if depth >= 32 && node.is_some() {
            self.truncated = true;
            return;
        }
        while let Some(cur) = node {
            if self.done(named) {
                return;
            }
            self.remaining -= 1;
            if self.allowed(&cur) {
                if let Some(row) = self.read(&cur) {
                    self.controls.push(row);
                }
                self.visit(&cur, depth + 1, named);
            }
            if self.done(named) {
                return;
            }
            node = unsafe {
                walker
                    .GetNextSiblingElementBuildCache(&cur, &cache)
                    .ok()
            };
        }
    }

    fn probe(&mut self, x: i32, y: i32) {
        let (Some(walker), Some(cache)) = (self.walker.as_ref(), self.cache.as_ref()) else {
            return;
        };
        let Some(hit) = self.hit(x, y, None) else {
            return;
        };
        let Ok(node) = (unsafe { hit.BuildUpdatedCache(cache) }) else {
            return;
        };
        let mut ancestor = Some(node.clone());
        for _ in 0..32 {
            let Some(cur) = ancestor else {
                return;
            };
            if !self.allowed(&cur) {
                return;
            }
            let parent = unsafe { walker.GetParentElementBuildCache(&cur, cache).ok() };
            if let Some(ref p) = parent {
                if compare_elements(self.uia, p, &self.root) {
                    let Some(row) = self.read(&node) else {
                        return;
                    };
                    let has_invoke = unsafe {
                        node.GetCurrentPattern(UIA_InvokePatternId)
                            .ok()
                            .and_then(|u| u.cast::<IUIAutomationInvokePattern>().ok())
                            .is_some()
                    };
                    self.pointer_only = row.role == "button" && !has_invoke;
                    if !self.pointer_only {
                        self.target = Some(node);
                    }
                    self.controls.push(row);
                    return;
                }
            }
            ancestor = parent;
        }
    }

    fn press(&self) -> bool {
        self.activate(true)
    }

    /// Activate the probed target via COM UIA (`InvokePattern`, or `SelectionItemPattern` for
    /// tabs/radios, or `TogglePattern` for checkboxes/switches) without moving the cursor.
    fn activate(&self, button_only: bool) -> bool {
        let Some(ref target) = self.target else {
            return false;
        };
        if self.controls.len() != 1 {
            return false;
        }
        if button_only && self.controls[0].role != "button" {
            return false;
        }
        unsafe {
            let Some(ref cache) = self.cache else {
                return false;
            };
            let Ok(current) = target.BuildUpdatedCache(cache) else {
                return false;
            };
            if !self.allowed(&current) {
                return false;
            }
            let Some(fresh) = self.read(&current) else {
                return false;
            };
            if fresh != self.controls[0] {
                return false;
            }
            if !current
                .CurrentIsEnabled()
                .map(|b| b.as_bool())
                .unwrap_or(false)
                || !self.active()
            {
                return false;
            }
            if let Ok(unknown) = target.GetCurrentPattern(UIA_InvokePatternId) {
                if let Ok(invoke) = unknown.cast::<IUIAutomationInvokePattern>() {
                    if invoke.Invoke().is_ok() {
                        return true;
                    }
                }
            }
            if !button_only {
                if matches!(fresh.role.as_str(), "tab" | "radio") {
                    if let Ok(unknown) = target.GetCurrentPattern(UIA_SelectionItemPatternId) {
                        if let Ok(sel) = unknown.cast::<IUIAutomationSelectionItemPattern>() {
                            if sel.Select().is_ok() {
                                return true;
                            }
                        }
                    }
                }
                if matches!(fresh.role.as_str(), "checkbox" | "switch") {
                    if let Ok(unknown) = target.GetCurrentPattern(UIA_TogglePatternId) {
                        if let Ok(toggle) = unknown.cast::<IUIAutomationTogglePattern>() {
                            if toggle.Toggle().is_ok() {
                                return true;
                            }
                        }
                    }
                }
            }
            false
        }
    }

    fn into_output(self) -> ViewOutput {
        ViewOutput {
            window: self.window,
            controls: self.controls,
            truncated: self.truncated,
            pointer_only: self.pointer_only,
        }
    }
}

// Keep unused import warning clean if needed.
#[allow(dead_code)]
type _UnusedEc = IUIAutomationExpandCollapsePattern;

fn run() -> i32 {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() {
            eprintln!("CoInitializeEx failed: {hr:?}");
            return 1;
        }
    }
    let code = run_inner();
    unsafe {
        CoUninitialize();
    }
    code
}

fn run_inner() -> i32 {
    let uia: IUIAutomation =
        match unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) } {
            Ok(v) => v,
            Err(e) => {
                eprintln!("CoCreateInstance failed: {e:?}");
                return 1;
            }
        };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut lines = stdin.lock().lines();

    let first_line = match lines.next() {
        Some(Ok(l)) => l,
        _ => return 0,
    };
    let clean_first = first_line.trim_start_matches('\u{feff}');
    let req: Request = match serde_json::from_str(clean_first) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("JSON parse failed: {e} on {clean_first:?}");
            return 1;
        }
    };

    if req.follow {
        let mut current = Some(req);
        while let Some(r) = current {
            let mut reply = FollowReply {
                id: r.id,
                focus: None,
                view: None,
                invoked: None,
                found: None,
            };
            if let Some(ref words) = r.find {
                let at = (!r.anywhere).then_some(POINT { x: r.x, y: r.y });
                reply.found = find_named(&uia, r.self_pid, words, at, r.reach);
            } else if r.invoke && r.self_pid > 0 {
                let mut did_invoke = false;
                if let Some(ref win) = r.window {
                    if !win.is_empty() {
                        if let Some(mut view) = ActiveWindow::new(&uia, r.self_pid, None) {
                            if view.window == *win {
                                view.probe(r.x, r.y);
                                let id_ok = r
                                    .target_id
                                    .as_deref()
                                    .is_none_or(|tid| {
                                        view.controls
                                            .first()
                                            .is_some_and(|c| c.id == tid)
                                    });
                                if id_ok {
                                    did_invoke = view.activate(false);
                                }
                            }
                        }
                    }
                }
                reply.invoked = Some(did_invoke);
            } else if r.named && r.self_pid > 0 {
                if let Some(mut view) = ActiveWindow::new(&uia, r.self_pid, None) {
                    view.walk(true);
                    if view.active() {
                        reply.view = Some(view.into_output());
                    }
                }
            } else if let Some(ref win) = r.window {
                if !win.is_empty() && r.self_pid > 0 {
                    if let Some(mut view) = ActiveWindow::new(&uia, r.self_pid, None) {
                        if view.window == *win {
                            view.probe(r.x, r.y);
                            if view.active() {
                                reply.view = Some(view.into_output());
                            }
                        }
                    }
                }
            } else if r.self_pid > 0 {
                reply.focus = ActiveWindow::focus(&uia, r.self_pid);
            }
            if serde_json::to_writer(&mut out, &reply).is_err()
                || writeln!(out).is_err()
                || out.flush().is_err()
            {
                return 0;
            }
            current = match lines.next() {
                Some(Ok(l)) => serde_json::from_str(&l).ok(),
                _ => None,
            };
        }
        return 0;
    }

    // One-shot mode: signal ready immediately!
    if writeln!(out, "\"ready\"").is_err() || out.flush().is_err() {
        return 1;
    }

    let anchor = req.at.map(|p| POINT { x: p.x, y: p.y });
    let mut view = match ActiveWindow::new(&uia, req.self_pid, anchor) {
        Some(v) => v,
        None => return 1,
    };

    if let Some(ref win) = req.window {
        if !win.is_empty() {
            if view.window != *win {
                return 1;
            }
            view.probe(req.x, req.y);
        } else {
            view.walk(req.named);
        }
    } else {
        view.walk(req.named);
    }

    if !view.active() {
        return 1;
    }

    let output = ViewOutput {
        window: view.window.clone(),
        controls: view.controls.clone(),
        truncated: view.truncated,
        pointer_only: view.pointer_only,
    };
    if serde_json::to_writer(&mut out, &output).is_err()
        || writeln!(out).is_err()
        || out.flush().is_err()
    {
        return 1;
    }

    if req.press {
        if let Some(Ok(ack)) = lines.next() {
            if ack == "invoke" {
                let ok = view.press();
                let _ = writeln!(out, "{}", if ok { "true" } else { "false" });
                let _ = out.flush();
            }
        }
    }
    0
}

fn main() {
    std::process::exit(run());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thing(name: &str, clickable: bool, left: i32, top: i32, w: i32, h: i32) -> Named {
        Named { name: name.into(), clickable, rect: RECT { left, top, right: left + w, bottom: top + h } }
    }

    fn first(found: &[Named], words: &str, x: i32, y: i32) -> Option<usize> {
        meant(found, words, x, y, 300.0).first().copied()
    }

    #[test]
    fn the_words_count_more_than_a_small_miss() {
        let bar = [
            thing("Bokmärken", true, 100, 100, 80, 30),
            thing("Hämtade filer", true, 100, 140, 80, 30),
            thing("Hämtade filer – hjälp", true, 100, 105, 80, 30),
        ];
        // It points at the wrong button, and the right one is just below.
        assert_eq!(first(&bar, "Hämtade filer", 120, 112), Some(1));
        assert_eq!(first(&bar, " hämtade  FILER… ", 120, 112), Some(1));
        assert_eq!(first(&bar, "Inställningar", 120, 112), None);
        assert_eq!(first(&bar, "  ", 120, 112), None);
    }

    #[test]
    fn of_two_with_the_same_words_the_nearest_is_meant() {
        let rows = [
            thing("Ta bort", true, 800, 100, 60, 30),
            thing("Ta bort", true, 800, 200, 60, 30),
            thing("Ta bort", true, 800, 900, 60, 30),
        ];
        assert_eq!(first(&rows, "Ta bort", 790, 190), Some(1));
        // Too far away to be what someone points at.
        assert_eq!(first(&rows, "Ta bort", 100, 560), None);
    }

    #[test]
    fn without_a_place_only_a_single_one_is_found() {
        let page = [
            thing("Skicka", false, 510, 505, 40, 15),
            thing("Skicka", true, 500, 500, 60, 25),
            thing("Skicka senare", true, 600, 500, 60, 25),
            thing("Ta bort", true, 800, 100, 60, 30),
            thing("Ta bort", true, 800, 200, 60, 30),
            thing("Spara som", true, 10, 10, 60, 30),
        ];
        assert_eq!(the_only_one(&page, "skicka"), Some(1), "the button and not its text");
        assert_eq!(the_only_one(&page, "Ta bort"), None, "it could be either of them");
        assert_eq!(the_only_one(&page, "Spara"), Some(5));
        assert_eq!(the_only_one(&page, "Avbryt"), None);
        assert_eq!(the_only_one(&page, " "), None);
    }

    #[test]
    fn a_button_comes_before_the_text_on_it_and_before_other_text() {
        let page = [
            thing("Skicka", false, 510, 505, 40, 15),
            thing("Skicka", true, 500, 500, 60, 25),
            thing("Tryck på Skicka när du är klar", false, 300, 540, 400, 20),
        ];
        assert_eq!(first(&page, "Skicka", 470, 545), Some(1));
        // Text is fine when nothing else has the words.
        assert_eq!(first(&page[..1], "Skicka", 505, 510), Some(0));
        assert_eq!(first(&page[2..], "Skicka", 470, 545), None);
    }
}
