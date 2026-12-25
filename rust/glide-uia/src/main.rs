// Native Windows UI Automation helper binary (glide-uia.exe).
// Replaces the PowerShell + inline C# Add-Type helper in app/controls/windows.js
// with direct Win32 COM IUIAutomation calls, cutting cold start from ~1.5s to ~15ms
// while preserving the exact stdin/stdout JSON-lines protocol and security invariants.
#![cfg(windows)]

mod find;
#[cfg(test)]
mod made_up_tree;
mod names;
mod read;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, BufRead, Write};
use std::mem::size_of;
use std::time::Instant;

use windows::core::{Interface, VARIANT};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElemsize,
    SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayGetVartype, SafeArrayUnaccessData,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::{VT_BOOL, VT_I4};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTogglePattern, IUIAutomationTreeWalker, UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
    UIA_IsTextPatternAvailablePropertyId, UIA_IsTogglePatternAvailablePropertyId, UIA_IsValuePatternAvailablePropertyId,
    UIA_LegacyIAccessibleStatePropertyId, UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_ProcessIdPropertyId,
    UIA_RadioButtonControlTypeId, UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId,
    UIA_SpinnerControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TogglePatternId,
    UIA_ToggleToggleStatePropertyId, UIA_ValueIsReadOnlyPropertyId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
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
    /// Something to find (see find.rs).
    #[serde(default)]
    wanted: Option<find::Wanted>,
    /// Get the window in front to tell what is in it.
    #[serde(default)]
    wake: bool,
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
        let w = r.right.saturating_sub(r.left) as f64;
        let h = r.bottom.saturating_sub(r.top) as f64;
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
            width: r.right.saturating_sub(r.left).max(0) as f64,
            height: r.bottom.saturating_sub(r.top).max(0) as f64,
        }
    }
}

#[derive(Serialize)]
struct FocusInfo {
    window: String,
    frame: Option<Place>,
    field: Option<Place>,
    /// Whether what has the keyboard can be written in. Missing when the app doesn't tell.
    #[serde(skip_serializing_if = "Option::is_none")]
    writes: Option<bool>,
    /// It's a box with one line, such as one to search in.
    #[serde(rename = "oneLine")]
    one_line: bool,
    /// It's in a menu.
    menu: bool,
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
    answer: Option<find::Answer>,
}

fn owner_of(window: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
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
    const MAX_RUNTIME_ID_LEN: i64 = 4096;
    unsafe {
        let sa = element.GetRuntimeId().ok()?;
        if sa.is_null() {
            return None;
        }
        let mut result = None;
        let dim_ok = SafeArrayGetDim(sa) == 1
            && SafeArrayGetElemsize(sa) == size_of::<i32>() as u32
            && SafeArrayGetVartype(sa).is_ok_and(|vt| vt == VT_I4);
        if dim_ok {
            if let (Ok(l), Ok(u)) = (SafeArrayGetLBound(sa, 1), SafeArrayGetUBound(sa, 1)) {
                let len = i64::from(u) - i64::from(l) + 1;
                if (1..=MAX_RUNTIME_ID_LEN).contains(&len) {
                    let mut ptr = std::ptr::null_mut();
                    if SafeArrayAccessData(sa, &mut ptr).is_ok() && !ptr.is_null() {
                        if (ptr as usize).is_multiple_of(std::mem::align_of::<i32>()) {
                            let slice = std::slice::from_raw_parts(ptr as *const i32, len as usize);
                            let mut buf = String::with_capacity(prefix.len() + 1 + len as usize * 6);
                            buf.push_str(prefix);
                            buf.push(':');
                            for (i, v) in slice.iter().enumerate() {
                                if i > 0 {
                                    buf.push('.');
                                }
                                buf.push_str(&v.to_string());
                            }
                            result = Some(sha256_hex(&buf));
                        }
                        let _ = SafeArrayUnaccessData(sa);
                    }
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

/// Whether someone can write in it. Only what kind of thing it is gets read, and
/// never what stands in it.
fn takes_text(element: &IUIAutomationElement) -> Option<bool> {
    unsafe {
        let kind = element.CurrentControlType().ok()?;
        let has = |property| element.GetCurrentPropertyValue(property).ok().and_then(|v| variant_bool(&v));
        if element.CurrentIsPassword().is_ok_and(|p| p.as_bool()) {
            return Some(true);
        }
        // A file in a list has a value too, since its name can be changed.
        if find::is_pressed(kind) {
            return Some(false);
        }
        if has(UIA_IsValuePatternAvailablePropertyId) == Some(true) {
            return has(UIA_ValueIsReadOnlyPropertyId).map(|only_read| !only_read);
        }
        // Word tells about its text but has no value. Others, such as a terminal, call
        // themselves plain text, which says nothing about whether one can write there.
        const READ_ONLY: i32 = 0x40;
        let is_document = kind == UIA_DocumentControlTypeId || kind == UIA_EditControlTypeId;
        let state = element.GetCurrentPropertyValue(UIA_LegacyIAccessibleStatePropertyId).ok().and_then(|v| variant_i32(&v));
        (is_document && has(UIA_IsTextPatternAvailablePropertyId) == Some(true)).then(|| state.is_none_or(|state| state & READ_ONLY == 0))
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
                writes: None,
                one_line: false,
                menu: false,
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
                    info.writes = takes_text(&element);
                    info.menu = element.CurrentControlType().is_ok_and(|kind| kind == UIA_MenuItemControlTypeId || kind == UIA_MenuControlTypeId);
                    if let Ok(mut rect) = element.CurrentBoundingRectangle() {
                        let is_box = |kind| kind == UIA_EditControlTypeId || kind == UIA_ComboBoxControlTypeId;
                        let high = (rect.bottom - rect.top) * 96 / GetDpiForWindow(view.handle).max(96) as i32;
                        info.one_line = info.writes == Some(true) && high <= 56 && element.CurrentControlType().is_ok_and(is_box);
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

/// Read one UTF-8 JSON line from `reader`, capping allocation to `max_bytes`.
fn read_line_bounded<R: BufRead>(reader: &mut R, max_bytes: usize) -> Option<String> {
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        let chunk = match reader.fill_buf() {
            Ok([]) => break,
            Ok(c) => c,
            Err(_) => return None,
        };
        if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total.saturating_add(take) > max_bytes {
                return None;
            }
            buf.extend_from_slice(&chunk[..take]);
            reader.consume(take);
            break;
        }
        let len = chunk.len();
        if total.saturating_add(len) > max_bytes {
            return None;
        }
        buf.extend_from_slice(chunk);
        total += len;
        reader.consume(len);
    }
    if buf.is_empty() {
        return None;
    }
    if buf.ends_with(b"\n") {
        buf.pop();
    }
    if buf.ends_with(b"\r") {
        buf.pop();
    }
    String::from_utf8(buf).ok()
}

fn run_inner() -> i32 {
    const MAX_LINE_BYTES: usize = 1024 * 1024;
    // Places are in real pixels on every screen, whatever its scale.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let uia: IUIAutomation =
        match unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) } {
            Ok(v) => v,
            Err(e) => {
                eprintln!("CoCreateInstance failed: {e:?}");
                return 1;
            }
        };
    // An app that doesn't answer mustn't keep Glide waiting.
    if let Ok(patient) = uia.cast::<IUIAutomation2>() {
        unsafe {
            let _ = patient.SetConnectionTimeout(700);
            let _ = patient.SetTransactionTimeout(900);
        }
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut reader = stdin.lock();

    let first_line = match read_line_bounded(&mut reader, MAX_LINE_BYTES) {
        Some(l) => l,
        None => return 0,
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
        let finder = find::Finder::new(uia.clone());
        let mut current = Some(req);
        while let Some(r) = current {
            let mut reply = FollowReply {
                id: r.id,
                focus: None,
                view: None,
                invoked: None,
                answer: None,
            };
            if let Some(ref wanted) = r.wanted {
                reply.answer = Some(finder.find(r.self_pid, wanted));
            } else if r.wake {
                finder.wake(r.self_pid);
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
                let there = r.at.as_ref().map(|at| POINT { x: at.x, y: at.y });
                if let Some(mut view) = ActiveWindow::new(&uia, r.self_pid, there) {
                    view.walk(true);
                    if view.active() {
                        reply.view = Some(view.into_output());
                    }
                }
            } else if let Some(ref win) = r.window {
                if !win.is_empty() && r.self_pid > 0 {
                    let pt = POINT { x: r.x, y: r.y };
                    let (under, front) = unsafe { (GetAncestor(WindowFromPoint(pt), GA_ROOT), GetForegroundWindow()) };
                    let anchor = (!under.0.is_null() && under != front).then_some(pt);
                    if let Some(mut view) = ActiveWindow::new(&uia, r.self_pid, anchor) {
                        if win == "*" || view.window == *win {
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
            current = read_line_bounded(&mut reader, MAX_LINE_BYTES)
                .and_then(|l| serde_json::from_str(&l).ok());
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
        if let Some(ack) = read_line_bounded(&mut reader, MAX_LINE_BYTES) {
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
