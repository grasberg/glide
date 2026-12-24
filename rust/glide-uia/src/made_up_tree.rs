//! Only for tests: the real `Finder` on made-up windows, with made-up text to read. It
//! runs in a process and on a desktop of its own, which is never shown. Nothing is sent to
//! any window, and none of the person's own is looked at.
#![allow(non_upper_case_globals)]

use crate::find::{Finder, Wanted};
use crate::read::{There, Word, HIGH, WIDE};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{implement, w, Interface, BSTR, HSTRING, PCWSTR, PWSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, SAFEARRAY};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::System::Variant::VT_I4;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::*;

/// The window in front. A desktop that nobody sees has none.
pub static IN_FRONT: AtomicIsize = AtomicIsize::new(0);
/// What can be read on the made-up screen.
static WRITTEN: Mutex<Option<Vec<Vec<Word>>>> = Mutex::new(None);

/// A picture, or a word that nobody can read. One that begins with `~` can only be read closely, and
/// one with `=` only when the picture isn't enlarged.
const NOBODY_READS: &str = "?";

/// What a perfect reader would read there.
pub fn written_in(area: &RECT, enlarged: bool) -> Option<Vec<Vec<Word>>> {
    let is_read = |text: &str| text != NOBODY_READS && !text.starts_with('~') && !(enlarged && text.starts_with('='));
    let mut lines = written_on(area, WRITTEN.lock().unwrap().as_ref()?, &is_read);
    for word in lines.iter_mut().flatten() {
        word.text = word.text.trim_start_matches('=').to_string();
    }
    Some(lines)
}

/// The same for the very thing at a place, and whether anything is there.
pub fn written_at(at: POINT) -> Option<There> {
    let written = WRITTEN.lock().unwrap();
    let written = written.as_ref()?;
    let around = |wide: i32, high: i32| RECT { left: at.x - wide, top: at.y - high, right: at.x + wide, bottom: at.y + high };
    let mut lines = written_on(&around(WIDE, HIGH), written, &|text| text != NOBODY_READS);
    for word in lines.iter_mut().flatten() {
        word.text = word.text.trim_start_matches(['~', '=']).to_string();
    }
    let is_there = |r: &RECT| r.left < at.x + 14 && r.right > at.x - 14 && r.top < at.y + 10 && r.bottom > at.y - 10;
    Some(There { lines, drawn: written.iter().flatten().any(|word| is_there(&word.rect)) })
}

fn written_on(area: &RECT, written: &[Vec<Word>], is_read: &dyn Fn(&str) -> bool) -> Vec<Vec<Word>> {
    let inside = |r: &RECT| r.left >= area.left && r.right <= area.right && r.top >= area.top && r.bottom <= area.bottom;
    let line = |line: &Vec<Word>| line.iter().filter(|w| inside(&w.rect) && is_read(&w.text)).cloned().collect::<Vec<_>>();
    written.iter().map(line).filter(|line| !line.is_empty()).collect()
}

/// Left, top, width and height, in pixels on the screen.
type Place = [i32; 4];

/// Something that takes longer to tell what it is than anyone waits.
const SLOW: &str = "slow";
/// Something in an app that is busy, and takes a while to tell what is at a place.
const BUSY: &str = "busy";
/// Something on a page in a browser that only guesses what is at a place when someone asks, and
/// knows it a moment later.
const GUESSES: &str = "guesses";
/// Something that doesn't say whether it can be used.
const SILENT: &str = "Tyst";
/// The last place that it was asked about, and since when.
static GUESSED: Mutex<Option<((i32, i32), Instant)>> = Mutex::new(None);
/// How many times anyone has asked what is at a place.
static ASKED: AtomicU32 = AtomicU32::new(0);

/// Something in a window.
#[derive(Clone)]
struct Thing {
    name: String,
    kind: UIA_CONTROLTYPE_ID,
    place: Place,
    inside: Vec<Thing>,
    /// How far a list or a page has been scrolled.
    scrolled: i32,
    rows: Rows,
    /// It's shown in grey and can't be used now.
    grey: bool,
    /// Whether it's on, or chosen.
    on: Option<bool>,
}

/// What a list knows about the rows that can't be seen.
#[derive(Clone, Copy, PartialEq)]
enum Rows {
    /// Each of them knows how to get there.
    KnowTheWay,
    /// Only what they are called, as in an older program.
    Named,
    /// They aren't there until someone asks the list for one by its name.
    Made,
}

fn thing(kind: UIA_CONTROLTYPE_ID, name: &str, place: Place, inside: Vec<Thing>) -> Thing {
    Thing { name: name.into(), kind, place, inside, scrolled: 0, rows: Rows::KnowTheWay, grey: false, on: None }
}

fn in_grey(it: Thing) -> Thing {
    Thing { grey: true, ..it }
}

fn that_is(on: bool, it: Thing) -> Thing {
    Thing { on: Some(on), ..it }
}

fn button(name: &str, place: Place) -> Thing {
    thing(UIA_ButtonControlTypeId, name, place, vec![])
}

const TOWNS: [&str; 12] = ["Arboga", "Borås", "Falun", "Gävle", "Kalmar", "Kiruna", "Luleå", "Malmö", "Umeå", "Visby", "Örebro", "Östersund"];

/// A list with 36 pixels for each town.
fn towns(name: &str, place: Place, scrolled: i32) -> Thing {
    let row = |(i, town): (usize, &&str)| thing(UIA_ListItemControlTypeId, town, [place[0], place[1] + 36 * i as i32, place[2], 36], vec![]);
    Thing { scrolled, ..thing(UIA_ListControlTypeId, name, place, TOWNS.iter().enumerate().map(row).collect()) }
}

fn text(name: &str, place: Place) -> Thing {
    thing(UIA_TextControlTypeId, name, place, vec![])
}

fn page(inside: Vec<Thing>) -> Thing {
    thing(UIA_DocumentControlTypeId, "A page", [0, 80, 1000, 620], inside)
}

/// The buttons that every window has in its corner.
fn corner(right: i32, top: i32) -> Vec<Thing> {
    vec![button("Minimera", [right - 138, top, 46, 36]), button("Återställ", [right - 92, top, 46, 36]), button("Stäng", [right - 46, top, 46, 36])]
}

struct Window {
    class: &'static str,
    place: Place,
    things: Vec<Thing>,
}

// ---------------------------------------------------------------- the made-up windows

struct Node {
    name: String,
    kind: UIA_CONTROLTYPE_ID,
    place: Place,
    parent: Option<usize>,
    children: Vec<usize>,
    /// The list or the page that it's in, which can be scrolled.
    list: Option<usize>,
    /// How far this one has been scrolled, and how far it goes.
    scrolled: AtomicI32,
    most: i32,
    rows: Rows,
    grey: bool,
    on: Option<bool>,
}

struct Tree {
    window: isize,
    nodes: Vec<Node>,
}

impl Tree {
    fn of(window: HWND, all: &Thing) -> Arc<Self> {
        fn add(nodes: &mut Vec<Node>, thing: &Thing, parent: Option<usize>) -> usize {
            let at = nodes.len();
            let scrolls = |kind: UIA_CONTROLTYPE_ID| kind == UIA_ListControlTypeId || kind == UIA_DocumentControlTypeId;
            let list = parent.and_then(|up| if scrolls(nodes[up].kind) { Some(up) } else { nodes[up].list });
            let [_, top, _, height] = thing.place;
            let end = thing.inside.iter().filter(|_| scrolls(thing.kind)).map(|it| it.place[1] + it.place[3]).max();
            nodes.push(Node {
                name: thing.name.clone(), kind: thing.kind, place: thing.place, parent, children: Vec::new(), list,
                scrolled: AtomicI32::new(thing.scrolled), most: end.map_or(0, |end| (end - top - height).max(0)), rows: thing.rows,
                grey: thing.grey, on: thing.on,
            });
            for child in &thing.inside {
                let child = add(nodes, child, Some(at));
                nodes[at].children.push(child);
            }
            at
        }
        let mut nodes = Vec::new();
        add(&mut nodes, all, None);
        Arc::new(Self { window: window.0 as isize, nodes })
    }

    /// The list that something is in, the page around that, and so on.
    fn lists(&self, at: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(self.nodes[at].list, |list| self.nodes[*list].list)
    }

    /// Where something is now.
    fn place(&self, at: usize) -> Place {
        let [left, top, width, height] = self.nodes[at].place;
        [left, top - self.lists(at).map(|list| self.nodes[list].scrolled.load(Ordering::SeqCst)).sum::<i32>(), width, height]
    }

    /// What the list that it's in knows about it.
    fn rows(&self, at: usize) -> Rows {
        self.nodes[at].list.map_or(Rows::KnowTheWay, |list| self.nodes[list].rows)
    }

    /// Whether anyone can see it.
    fn is_shown(&self, at: usize) -> bool {
        let [left, top, width, height] = self.place(at);
        self.lists(at).chain([0]).all(|list| {
            let [l, t, w, h] = self.place(list);
            left < l + w && l < left + width && top < t + h && t < top + height
        })
    }
}

/// A row in a list, which knows how to get there.
#[implement(IScrollItemProvider, IVirtualizedItemProvider)]
struct Row {
    tree: Arc<Tree>,
    at: usize,
}

impl IVirtualizedItemProvider_Impl for Row_Impl {
    fn Realize(&self) -> Told<()> {
        self.ScrollIntoView()
    }
}

impl IScrollItemProvider_Impl for Row_Impl {
    fn ScrollIntoView(&self) -> Told<()> {
        let nodes = &self.tree.nodes;
        let mut inside = self.at;
        let mut turns = Vec::new();
        for list in self.tree.lists(self.at) {
            let from = nodes[list].scrolled.load(Ordering::SeqCst);
            let top = nodes[inside].place[1] - nodes[list].place[1];
            let shows = top >= from && top + nodes[inside].place[3] <= from + nodes[list].place[3];
            turns.push((list, from, if shows { from } else { (top - 40).clamp(0, nodes[list].most) }));
            inside = list;
        }
        // Many apps glide there.
        let tree = self.tree.clone();
        std::thread::spawn(move || for part in 1..=8 {
            std::thread::sleep(Duration::from_millis(25));
            for (list, from, to) in &turns {
                tree.nodes[*list].scrolled.store(from + (to - from) * part / 8, Ordering::SeqCst);
            }
        });
        Ok(())
    }
}

/// A list or a page that goes on further down.
#[implement(IScrollProvider, IItemContainerProvider)]
struct List {
    tree: Arc<Tree>,
    at: usize,
}

impl IItemContainerProvider_Impl for List_Impl {
    fn FindItemByProperty(&self, _: Option<&IRawElementProviderSimple>, property: UIA_PROPERTY_ID, value: &VARIANT) -> Told<IRawElementProviderSimple> {
        let wanted = BSTR::try_from(value)?.to_string();
        let found = self.tree.nodes[self.at].children.iter().find(|row| self.tree.nodes[**row].name == wanted);
        found.filter(|_| property == UIA_NamePropertyId).map_or_else(nothing, |at| Ok(Teller { tree: self.tree.clone(), at: *at }.into()))
    }
}

impl IScrollProvider_Impl for List_Impl {
    fn Scroll(&self, _: ScrollAmount, _: ScrollAmount) -> Told<()> {
        nothing()
    }
    fn SetScrollPercent(&self, _: f64, _: f64) -> Told<()> {
        nothing()
    }
    fn HorizontalScrollPercent(&self) -> Told<f64> {
        Ok(-1.0)
    }
    fn VerticalScrollPercent(&self) -> Told<f64> {
        let node = &self.tree.nodes[self.at];
        Ok(f64::from(node.scrolled.load(Ordering::SeqCst)) * 100.0 / f64::from(node.most))
    }
    fn HorizontalViewSize(&self) -> Told<f64> {
        Ok(100.0)
    }
    fn VerticalViewSize(&self) -> Told<f64> {
        let node = &self.tree.nodes[self.at];
        Ok(f64::from(node.place[3]) * 100.0 / f64::from(node.place[3] + node.most))
    }
    fn HorizontallyScrollable(&self) -> Told<BOOL> {
        Ok(false.into())
    }
    fn VerticallyScrollable(&self) -> Told<BOOL> {
        Ok((self.tree.nodes[self.at].most > 0).into())
    }
}

/// A box to tick, a switch or one of several to choose.
#[implement(IToggleProvider, ISelectionItemProvider)]
struct Switch {
    on: bool,
}

impl IToggleProvider_Impl for Switch_Impl {
    fn Toggle(&self) -> Told<()> {
        nothing()
    }
    fn ToggleState(&self) -> Told<ToggleState> {
        Ok(if self.on { ToggleState_On } else { ToggleState_Off })
    }
}

impl ISelectionItemProvider_Impl for Switch_Impl {
    fn Select(&self) -> Told<()> {
        nothing()
    }
    fn AddToSelection(&self) -> Told<()> {
        nothing()
    }
    fn RemoveFromSelection(&self) -> Told<()> {
        nothing()
    }
    fn IsSelected(&self) -> Told<BOOL> {
        Ok(self.on.into())
    }
    fn SelectionContainer(&self) -> Told<IRawElementProviderSimple> {
        nothing()
    }
}

/// Tells Windows about one thing in a tree.
#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot)]
struct Teller {
    tree: Arc<Tree>,
    at: usize,
}

type Told<T> = windows::core::Result<T>;

fn nothing<T>() -> Told<T> {
    Err(windows::core::Error::empty())
}

impl Teller {
    fn node(&self) -> &Node {
        &self.tree.nodes[self.at]
    }

    fn of(&self, at: Option<usize>) -> Told<IRawElementProviderFragment> {
        at.map_or_else(nothing, |at| Ok(Teller { tree: self.tree.clone(), at }.into()))
    }
}

impl IRawElementProviderSimple_Impl for Teller_Impl {
    fn ProviderOptions(&self) -> Told<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Told<windows::core::IUnknown> {
        let (tree, at) = (self.tree.clone(), self.at);
        let is_a_row = self.node().list.is_some() && ![UIA_TextControlTypeId, UIA_GroupControlTypeId].contains(&self.node().kind);
        let rows = tree.rows(at);
        let is_made = rows == Rows::Made && !tree.is_shown(at);
        match pattern {
            UIA_ScrollItemPatternId if is_a_row && rows != Rows::Named && !is_made => IScrollItemProvider::from(Row { tree, at }).cast(),
            UIA_VirtualizedItemPatternId if is_a_row && is_made => IVirtualizedItemProvider::from(Row { tree, at }).cast(),
            UIA_ItemContainerPatternId if self.node().rows == Rows::Made => IItemContainerProvider::from(List { tree, at }).cast(),
            UIA_ScrollPatternId if self.node().most > 0 => IScrollProvider::from(List { tree, at }).cast(),
            UIA_SelectionItemPatternId if self.node().kind == UIA_RadioButtonControlTypeId => self.node().on.map_or_else(nothing, |on| ISelectionItemProvider::from(Switch { on }).cast()),
            UIA_TogglePatternId if self.node().kind != UIA_RadioButtonControlTypeId => self.node().on.map_or_else(nothing, |on| IToggleProvider::from(Switch { on }).cast()),
            _ => nothing(),
        }
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Told<VARIANT> {
        let node = self.node();
        if node.name == SLOW && [UIA_NamePropertyId, UIA_ControlTypePropertyId].contains(&property) {
            std::thread::sleep(Duration::from_millis(1200));
        }
        Ok(match property {
            UIA_NamePropertyId => VARIANT::from(BSTR::from(node.name.as_str())),
            UIA_ControlTypePropertyId => VARIANT::from(node.kind.0),
            UIA_IsOffscreenPropertyId => VARIANT::from(!self.tree.is_shown(self.at)),
            UIA_IsPasswordPropertyId => VARIANT::from(false),
            UIA_IsEnabledPropertyId if node.name == SILENT => VARIANT::default(),
            UIA_IsEnabledPropertyId => VARIANT::from(!node.grey),
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(true),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Told<IRawElementProviderSimple> {
        if self.at == 0 { unsafe { UiaHostProviderFromHwnd(HWND(self.tree.window as *mut _)) } } else { nothing() }
    }
}

impl IRawElementProviderFragment_Impl for Teller_Impl {
    fn Navigate(&self, way: NavigateDirection) -> Told<IRawElementProviderFragment> {
        let node = self.node();
        let is_there = |at: &usize| self.tree.rows(*at) != Rows::Made || self.tree.is_shown(*at);
        let inside = |at: usize| self.tree.nodes[at].children.iter().copied().filter(is_there);
        let siblings = || node.parent.into_iter().flat_map(inside);
        self.of(match way {
            NavigateDirection_Parent => node.parent,
            NavigateDirection_NextSibling => siblings().find(|at| *at > self.at),
            NavigateDirection_PreviousSibling => siblings().take_while(|at| *at < self.at).last(),
            NavigateDirection_FirstChild => inside(self.at).next(),
            NavigateDirection_LastChild => inside(self.at).last(),
            _ => None,
        })
    }

    fn GetRuntimeId(&self) -> Told<*mut SAFEARRAY> {
        if self.at == 0 {
            return Ok(std::ptr::null_mut());
        }
        unsafe {
            let ids = SafeArrayCreateVector(VT_I4, 0, 2);
            for (i, id) in [UiaAppendRuntimeId as i32, self.at as i32].iter().enumerate() {
                SafeArrayPutElement(ids, &(i as i32), id as *const i32 as *const _)?;
            }
            Ok(ids)
        }
    }

    fn BoundingRectangle(&self) -> Told<UiaRect> {
        // An older program doesn't know where a row would be.
        let knows = self.tree.rows(self.at) != Rows::Named || self.tree.is_shown(self.at);
        let [left, top, width, height] = if knows { self.tree.place(self.at).map(f64::from) } else { [0.0; 4] };
        Ok(UiaRect { left, top, width, height })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Told<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Told<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> Told<IRawElementProviderFragmentRoot> {
        Ok(Teller { tree: self.tree.clone(), at: 0 }.into())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Teller_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Told<IRawElementProviderFragment> {
        // The deepest one there. What comes later lies on top.
        let nodes = &self.tree.nodes;
        ASKED.fetch_add(1, Ordering::SeqCst);
        if nodes.iter().any(|node| node.name == BUSY) {
            std::thread::sleep(Duration::from_millis(200));
        }
        if nodes.iter().any(|node| node.name == GUESSES) {
            let (place, mut guessed) = ((x as i32, y as i32), GUESSED.lock().unwrap());
            let since = guessed.filter(|(asked, _)| *asked == place).map_or_else(Instant::now, |(_, since)| since);
            *guessed = Some((place, since));
            if since.elapsed() < Duration::from_millis(30) {
                return self.of(Some(1));
            }
        }
        let mut at = 0;
        let is_there = |child: &usize| self.tree.is_shown(*child) && inside_of(self.tree.place(*child), (x as i32, y as i32));
        while let Some(child) = nodes[at].children.iter().rev().copied().find(is_there) {
            at = child;
        }
        self.of(Some(at))
    }

    fn GetFocus(&self) -> Told<IRawElementProviderFragment> {
        nothing()
    }
}

fn inside_of([left, top, width, height]: Place, (x, y): (i32, i32)) -> bool {
    x >= left && x < left + width && y >= top && y < top + height
}

static TREES: Mutex<Vec<Arc<Tree>>> = Mutex::new(Vec::new());

unsafe extern "system" fn answers(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_GETOBJECT && lparam.0 as i32 == UiaRootObjectId {
        let tree = TREES.lock().unwrap().iter().find(|tree| tree.window == window.0 as isize).cloned();
        if let Some(tree) = tree {
            let root: IRawElementProviderSimple = Teller { tree, at: 0 }.into();
            return UiaReturnRawElementProvider(window, wparam, lparam, &root);
        }
    }
    DefWindowProcW(window, message, wparam, lparam)
}

/// Windows' own list box, before it got to answer as one in an older program does.
static ITS_OWN: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn answers_as_an_older_one(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_GETOBJECT {
        return answers(window, message, wparam, lparam);
    }
    let its_own = |message, wparam, lparam| CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(ITS_OWN.load(Ordering::SeqCst)), window, message, wparam, lparam);
    let said = its_own(message, wparam, lparam);
    if message == LB_SETTOPINDEX {
        let top = its_own(LB_GETTOPINDEX, WPARAM(0), LPARAM(0)).0 as i32;
        let trees = TREES.lock().unwrap();
        trees.iter().find(|tree| tree.window == window.0 as isize).unwrap().nodes[0].scrolled.store(36 * top, Ordering::SeqCst);
    }
    said
}

/// Put these windows up, the last one on top. They live on a thread of their own.
fn put_up(windows: Vec<Window>) -> Vec<isize> {
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let module = GetModuleHandleW(None).unwrap();
        let mut up = Vec::new();
        for Window { class, place, things } in windows {
            let [left, top, width, height] = place;
            if class == LIST_BOX {
                let style = WS_POPUP | WS_VSCROLL | WINDOW_STYLE(LBS_NOINTEGRALHEIGHT as u32);
                let window = CreateWindowExW(WINDOW_EX_STYLE(0), w!("LISTBOX"), w!("A list"), style, left, top, width, height, None, None, module, None).unwrap();
                SendMessageW(window, LB_SETITEMHEIGHT, WPARAM(0), LPARAM(36));
                for town in TOWNS {
                    SendMessageW(window, LB_ADDSTRING, WPARAM(0), LPARAM(HSTRING::from(town).as_ptr() as isize));
                }
                TREES.lock().unwrap().push(Tree::of(window, &Thing { rows: Rows::Named, ..towns("Orter", place, 0) }));
                ITS_OWN.store(SetWindowLongPtrW(window, GWLP_WNDPROC, answers_as_an_older_one as *const () as isize), Ordering::SeqCst);
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(window, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                up.push(window.0 as isize);
                continue;
            }
            let controls = if class == DIALOG { DIALOG_HAS.as_slice() } else { &[] };
            let class = HSTRING::from(class);
            let kind = WNDCLASSW { lpfnWndProc: Some(answers), hInstance: module.into(), lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() };
            // It may be there already.
            RegisterClassW(&kind);
            let window = CreateWindowExW(WINDOW_EX_STYLE(0), &class, w!("A window"), WS_POPUP, left, top, width, height, None, None, module, None).unwrap();
            if controls.is_empty() {
                TREES.lock().unwrap().push(Tree::of(window, &thing(UIA_WindowControlTypeId, "A window", place, things)));
            }
            for (name, [left, top, width, height], style, on) in controls {
                let style = WS_CHILD | WS_VISIBLE | *style;
                let button = CreateWindowExW(WINDOW_EX_STYLE(0), w!("BUTTON"), &HSTRING::from(*name), style, *left, *top, *width, *height, window, None, module, None).unwrap();
                SendMessageW(button, BM_SETCHECK, WPARAM(usize::from(*on)), LPARAM(0));
            }
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(window, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            up.push(window.0 as isize);
        }
        tell.send(up).unwrap();
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            DispatchMessageW(&message);
        }
    });
    told.recv().unwrap()
}

fn take_down(up: &[isize]) {
    for window in up.iter().map(|window| HWND(*window as *mut _)) {
        unsafe {
            let _ = PostMessageW(window, WM_CLOSE, WPARAM(0), LPARAM(0));
            while IsWindow(window).as_bool() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

// ---------------------------------------------------------------- looking for things

/// What someone sees written in a place. Letters are 8 pixels wide.
fn written(words: &str, left: i32, top: i32) -> Vec<Word> {
    let mut at = left;
    let word = |word: &str| {
        let wide = 8 * word.chars().count() as i32;
        let rect = RECT { left: at, top, right: at + wide, bottom: top + 14 };
        at += wide + 5;
        Word { text: word.into(), rect }
    };
    words.split_whitespace().map(word).collect()
}

/// Something that the AI wants to click on, and what has to come of it.
#[derive(Clone)]
struct Want {
    words: &'static str,
    /// Which of several it is.
    beside: &'static str,
    at: Option<(i32, i32)>,
    /// It has been looked at closely.
    exact: bool,
    drag: bool,
    /// It can't be seen, and the app is asked to scroll there.
    scroll: bool,
    /// Whether it can be seen in the window here, or only in the list.
    seen: bool,
    list: bool,
    /// The app is too slow to tell what is in it.
    only_read: bool,
    /// Nobody has said where it is, so it has to be the only one that it can be.
    alone: bool,
    /// Where the click may end up.
    right: Place,
    /// Glide has to find it by itself. Otherwise the AI may get a closer look first.
    at_once: bool,
}

fn finds(words: &'static str, at: (i32, i32), right: Place) -> Want {
    Want { words, beside: "", at: Some(at), exact: false, drag: false, scroll: false, seen: false, list: false, only_read: false, alone: false, right, at_once: true }
}

/// The app is asked to scroll there.
fn scrolls(words: &'static str, at: (i32, i32), right: Place) -> Want {
    Want { scroll: true, exact: true, ..finds(words, at, right) }
}

/// It may be anywhere in the window here, or only in the list.
fn is_seen(words: &'static str, at: (i32, i32), right: Place) -> Want {
    Want { seen: true, ..finds(words, at, right) }
}

fn in_the_list(words: &'static str, at: (i32, i32), right: Place) -> Want {
    Want { list: true, ..is_seen(words, at, right) }
}

fn not_there(want: Want) -> Want {
    Want { at_once: false, ..want }
}

/// The same words are on several things, and this one stands beside something.
fn finds_beside(words: &'static str, beside: &'static str, at: (i32, i32), right: Place) -> Want {
    Want { beside, ..finds(words, at, right) }
}

fn never_beside(words: &'static str, at: (i32, i32), right: Place) -> Want {
    Want { at_once: false, ..finds(words, at, right) }
}

fn never_beside_that(words: &'static str, beside: &'static str, at: (i32, i32), right: Place) -> Want {
    Want { at_once: false, ..finds_beside(words, beside, at, right) }
}

/// The AI has looked closely at the place.
fn closely(want: Want) -> Want {
    Want { exact: true, ..want }
}

struct Scene {
    windows: Vec<Window>,
    written: Vec<Vec<Word>>,
    wants: Vec<Want>,
}

const BROWSER: &str = "Chrome_WidgetWin_1";
const EXPLORER: &str = "CabinetWClass";
const NOWHERE: Place = [0; 4];
/// Windows' own, with the towns in it. It only tells what they are called.
const LIST_BOX: &str = "LISTBOX";
/// With Windows' own buttons, as in an older program. Windows itself tells about them.
const DIALOG: &str = "#32770 made up";
const DIALOG_HAS: [(&str, Place, WINDOW_STYLE, bool); 5] = [
    ("Skicka", [100, 100, 120, 32], WS_DISABLED, false),
    ("Avbryt", [260, 100, 120, 32], WINDOW_STYLE(0), false),
    ("Kom ihåg mig", [100, 200, 200, 24], WINDOW_STYLE(BS_AUTOCHECKBOX as u32), true),
    ("Ljud", [100, 240, 200, 24], WINDOW_STYLE(BS_AUTOCHECKBOX as u32), false),
    ("Varje dag", [100, 280, 200, 24], WINDOW_STYLE(BS_AUTORADIOBUTTON as u32), true),
];

fn one(class: &'static str, things: Vec<Thing>) -> Vec<Window> {
    vec![Window { class, place: [0, 0, 1000, 700], things }]
}

const SCENES: [&str; 175] = [
    "the_only_one", "the_only_one_in_a_menu",
    "grey_and_on", "an_older_dialog", "a_grey_picture", "in_a_longer_text",
    "a_word_drawn_on_a_button", "a_row_without_a_name", "words_on_flat_cards",
    "words_above_the_list", "a_column_called_favourites", "a_menu_that_is_level_with_the_rows", "a_menu_that_is_level_with_flat_rows", "two_even_lines",
    "two_even_lines_with_words", "two_lists_beside_each_other", "chats_beside_mails", "a_folder_called_the_bin", "hearts_between_flat_cards",
    "dots_on_flat_cards", "dots_on_cards", "a_menu_in_another_order", "a_menu_beside_flat_rows", "a_star_and_a_bin", "a_star_and_a_bin_on_flat_rows",
    "a_bin_below_the_dots", "a_bin_below_the_dots_in_a_list", "dots_and_a_heart_on_a_card", "a_bar_above_the_list", "only_the_first_has_her_name",
    "her_and_her_too", "plus_and_minus", "words_on_the_rows", "a_menu_beside_pictures", "busy_pictures",
    "long_list", "drawn_rows", "images_in_cells", "nothing_in_cells", "a_week_of_images", "a_week_of_buttons",
    "pictures_on_rows", "pictures_on_flat_rows", "pictures_on_cards",
    "too_slow_to_tell",
    "a_slow_page",
    "slow_bins", "slow_buttons", "slow_reports", "slow_boxes", "slow_files",
    "cards_that_are_drawn",
    "buttons_in_colors",
    "names_alike_that_are_drawn",
    "the_same_on_every_row",
    "a_name_beside_a_longer_one",
    "a_picture_with_more_in_its_name",
    "a_link_in_a_text",
    "a_word_that_is_missed",
    "a_link_that_has_moved",
    "a_low_list",
    "an_older_list",
    "a_list_that_makes_its_rows",
    "list_behind",
    "two_lists",
    "a_full_box",
    "text_rows",
    "bills",
    "under_cookies",
    "hidden_menus",
    "arrow",
    "a_menu_beside_sections",
    "a_button_in_another",
    "flat_high_cards",
    "buttons_close_to_the_menu",
    "just_her_name_in_the_menu", "a_menu_and_a_flat_table",
    "one_is_chosen",
    "flat_list_and_section",
    "a_single_row",
    "flat_sections", "flat_cards", "flat_names_below", "flat_about_her",
    "a_longer_name_on_a_card", "budgets", "one_profile", "a_profile_with_more", "one_in_a_row", "hearts_with_words", "a_letter",
    "busy", "copy_and_copy_link", "two_pencils", "pencils_on_cards", "two_for_all", "herself_in_the_list", "are_you_sure",
    "chat_on_a_page", "people_with_pictures", "answers", "heart_and_save", "written_words", "named_hearts",
    "hearts_on_links",
    "videos", "week", "week_in_a_table",
    "the_same_customer", "edit_profile",
    "rows_of_cards_in_boxes",
    "menu_and_sections", "menu_and_sections_far", "long_menu", "sections_in_boxes", "two_columns", "merged_cells",
    "merged_in_a_table", "folder_and_heading", "folder_in_a_tree", "hearts", "hearts_in_cards", "one_heading",
    "one_heading_in_a_box", "only_drawn", "named_bins", "numbered_bins",
    "crosses", "rows_of_cards", "news_in_a_column", "high_rows", "linked_names", "touching_rows",
    "old_list", "toolbar", "slow", "two_panels", "mail", "order", "small_ones", "choices", "only_a_picture",
    "links_in_cells", "boxes_in_rows", "cards", "cards_in_words", "field_and_button", "customers", "days",
    "menu_beside", "bins",
    "menus", "neighbours", "switches_left",
    "simple", "banner", "banner_without_names", "banner_in_words", "panel", "dialog", "files", "rows", "icon_and_heading", "folders", "no_names", "tree",
    "names", "tabs", "signs", "calculator", "trash", "save", "classic", "close_below", "switches",
];

fn scene(name: &str) -> Scene {
    match name {
        // Towns in a list, where only the first ones can be seen, and people in rows without a
        // name. One link to “Kontakt” is only for those who can't see the page. In the list beside
        // it there is an Örebro, too.
        "long_list" => {
            let row = |i: usize, top: i32| [20, top + 36 * i as i32, 300, 36];
            let towns = TOWNS.iter().enumerate().map(|(i, name)| thing(UIA_ListItemControlTypeId, name, row(i, 100), vec![]));
            let her = thing(UIA_ListItemControlTypeId, "", row(0, 900), vec![text("Karin Ek", [40, 910, 80, 16])]);
            let more = [("Kontakt", 1000), ("X", 1100), ("", 1500)].map(|(name, top)| thing(UIA_ListItemControlTypeId, name, row(0, top), vec![]));
            let list = thing(UIA_ListControlTypeId, "Orter", [20, 100, 300, 240], towns.chain([her]).chain(more).collect());
            let another = thing(UIA_ListControlTypeId, "Kontor", [600, 100, 300, 240], vec![thing(UIA_ListItemControlTypeId, "Örebro", [600, 400, 300, 36], vec![])]);
            // Glide puts it 40 pixels from the top of the list.
            let then = [20, 140, 300, 36];
            let scrolls = |words: &'static str, right: Place| scrolls(words, (170, 225), right);
            Scene {
                windows: one(BROWSER, vec![page(vec![list, another, thing(UIA_HyperlinkControlTypeId, "Kontakt", [100, 705, 80, 20], vec![])])]),
                written: vec![],
                wants: vec![
                    // An AI may take for granted that it's there, between two that begin on N and S.
                    never_beside("Örebro", (170, 225), NOWHERE),
                    scrolls("Örebro", then),
                    finds("Örebro", (170, 225), then),
                    scrolls("Karin Ek", [40, 150, 80, 16]),
                    scrolls("Arboga", row(0, 100)),
                    Want { at_once: false, ..scrolls("Stockholm", NOWHERE) },
                    scrolls("Kontakt", then),
                    Want { exact: false, ..scrolls("Östersund", then) },
                    // A cross that can't be seen, when an AI points at something it calls that.
                    Want { at_once: false, exact: false, ..scrolls("X", NOWHERE) },
                    scrolls("X", then),
                ],
            }
        }
        // Two buttons, of which one can't be used yet, boxes to tick, a switch, and one of several to
        // choose. A row has a grey button in it.
        "grey_and_on" => {
            let tick = |name: &str, top: i32| thing(UIA_CheckBoxControlTypeId, name, [100, top, 160, 24], vec![]);
            let choice = |name: &str, top: i32| thing(UIA_RadioButtonControlTypeId, name, [400, top, 160, 24], vec![]);
            let row = thing(UIA_ListItemControlTypeId, "Faktura 1451", [100, 400, 600, 40], vec![text("Faktura 1451", [110, 412, 100, 16]), in_grey(button("Betala", [600, 404, 90, 32]))]);
            let things = vec![
                in_grey(button("Skicka", [100, 100, 120, 32])), button("Avbryt", [260, 100, 120, 32]), button(SILENT, [420, 100, 120, 32]),
                that_is(true, tick("Kom ihåg mig", 200)), that_is(false, tick("Ljud", 240)), that_is(true, button("Mörkt läge", [100, 300, 160, 32])),
                that_is(true, choice("Varje dag", 200)), that_is(false, choice("Varje vecka", 240)), row,
            ];
            Scene {
                windows: one(BROWSER, vec![page(things)]),
                written: vec![written("Skicka", 130, 109)],
                wants: GREY_AND_ON.iter().map(|(words, at, ..)| Want { at: *at, ..finds(words, (0, 0), [100, 100, 600, 340]) }).collect(),
            }
        }
        // Nothing tells what the button is called, but anyone can read it. The AI points beside it, or right at it.
        "a_grey_picture" => Scene {
            windows: one(BROWSER, vec![page(vec![text(GUESSES, [20, 600, 40, 20]), in_grey(button("", [500, 300, 120, 32]))])]),
            written: vec![written("Skicka", 535, 309)],
            wants: vec![finds("Skicka", (480, 316), [500, 300, 120, 32]), finds("Skicka", (560, 316), [500, 300, 120, 32])],
        },
        // Someone waits for “Klar”.
        "in_a_longer_text" => {
            let anywhere = |words: &'static str| Want { at: None, ..never_beside(words, (0, 0), [100, 200, 700, 14]) };
            Scene {
                windows: one(BROWSER, vec![page(vec![text("Klar om 3 minuter", [100, 200, 150, 14]), text("Exporten är klar", [600, 200, 150, 14]), text("Klart", [100, 400, 60, 14])])]),
                written: vec![written("Klar om 3 minuter", 100, 200), written("Exporten är klar", 600, 200), written("Klart", 100, 400)],
                wants: vec![anywhere("Klar"), Want { right: [100, 400, 60, 14], ..anywhere("Klart") }],
            }
        }
        "an_older_dialog" => Scene {
            windows: vec![Window { class: DIALOG, place: [0, 0, 700, 500], things: vec![] }],
            written: vec![],
            wants: DIALOG_HAS.iter().map(|(name, right, ..)| finds(name, (right[0] + 60, right[1] + 12), *right)).collect(),
        },
        // The first list goes on after the town, and the second one has ended by then.
        "an_older_list" => {
            let older = |left: i32| Window { class: LIST_BOX, place: [left, 100, 300, 240], things: vec![] };
            Scene {
                windows: vec![older(20), older(500)],
                written: vec![],
                wants: vec![
                    scrolls("Malmö", (170, 225), [20, 172, 300, 36]),
                    scrolls("Örebro", (650, 225), [500, 244, 300, 36]),
                    scrolls("Arboga", (650, 225), [500, 100, 300, 36]),
                    not_there(scrolls("Stockholm", (170, 225), NOWHERE)),
                ],
            }
        }
        // An older program with thousands of rows, or one that has much else to do. There is a
        // “Redigera” on every row, and a picture without words.
        "too_slow_to_tell" => {
            let slow = thing(UIA_ListItemControlTypeId, SLOW, [20, 700, 300, 36], vec![]);
            let mut list = towns("Orter", [20, 100, 300, 240], 0);
            list.inside.push(slow);
            let gear = button("Alternativ", [600, 20, 30, 30]);
            let rows = (0..4).flat_map(|i| [written(TOWNS[i], 30, 110 + 36 * i as i32), written("Redigera", 200, 110 + 36 * i as i32)]);
            let reads = |want: Want| Want { only_read: true, ..want };
            Scene {
                windows: one("WindowsForms10.Window.8.app.0", vec![list, gear]),
                written: rows.collect(),
                wants: vec![
                    reads(finds("Borås", (170, 190), [20, 136, 180, 36])),
                    reads(finds_beside("Redigera", "Falun", (230, 160), [190, 172, 80, 36])),
                    reads(in_the_list("Gävle", (170, 190), [20, 208, 180, 36])),
                    reads(not_there(in_the_list("Örebro", (170, 190), NOWHERE))),
                    reads(not_there(finds("kugghjul", (615, 35), [600, 20, 30, 30]))),
                    reads(not_there(finds("checkbox", (400, 300), NOWHERE))),
                    reads(not_there(scrolls("Örebro", (170, 190), NOWHERE))),
                ],
            }
        }
        // Customers on a page that is too slow to tell what is on it. To the left of each name is a
        // box, which can't be read.
        "a_slow_page" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 200 + 40 * i as i32;
                [thing(UIA_CheckBoxControlTypeId, "", [60, top + 12, 16, 16], vec![]), thing(UIA_HyperlinkControlTypeId, name, [220, top + 11, 90, 18], vec![])]
            };
            let letter = |(i, letter): (usize, &&str)| thing(UIA_HyperlinkControlTypeId, letter, [500 + 30 * i as i32, 100, 30, 30], vec![]);
            let names = ["Anna Lind", "Karin Ek", "Omar Haddad"];
            let rows = names.iter().enumerate().flat_map(row);
            let letters = ["Å", "Ä", "Ö"];
            let others = [button("Avbryt", [600, 300, 90, 32]), text(GUESSES, [20, 600, 40, 20])];
            let (tick, reads) = ([60, 252, 16, 16], |want: Want| Want { only_read: true, ..want });
            let mut written: Vec<Vec<Word>> = names.iter().enumerate().map(|(i, name)| self::written(name, 225, 213 + 40 * i as i32)).collect();
            written.push(self::written("Spara", 625, 420));
            Scene {
                windows: one(BROWSER, vec![page(rows.chain(letters.iter().enumerate().map(letter)).chain(others).collect())]),
                written,
                wants: vec![
                    // It's asked twice, or this would be nothing at all.
                    reads(finds("Ä", (545, 115), [530, 100, 30, 30])),
                    reads(finds("checkbox Karin Ek", (68, 260), tick)),
                    reads(finds("Karin Ek", (66, 262), tick)),
                    reads(Want { exact: true, ..finds("checkbox Karin Ek", (70, 258), tick) }),
                    reads(finds("Karin Ek", (240, 260), [220, 251, 90, 18])),
                    // Beside the box, and right at the one above. Her name isn't a box.
                    reads(not_there(finds("checkbox Karin Ek", (100, 260), tick))),
                    reads(not_there(finds("checkbox Karin Ek", (240, 260), tick))),
                    reads(not_there(finds("checkbox Karin Ek", (68, 220), tick))),
                    reads(not_there(Want { exact: true, ..finds("checkbox Karin Ek", (200, 260), NOWHERE) })),
                    // As when the page isn't slow: another button is there, so it's hardly the word below.
                    reads(not_there(finds("Spara", (645, 316), NOWHERE))),
                ],
            }
        }
        // Three cards that the page draws by itself. On the first one the words are read as they are,
        // on the second as a part of the line, and on the third not at all.
        "cards_that_are_drawn" => {
            let second = [394, 400, 72, 14];
            Scene {
                windows: one(BROWSER, vec![page(vec![])]),
                written: vec![
                    written("Visa allt", 100, 400), [written("1 042 kr", 330, 400), written("Visa allt", 394, 400)].concat(), written("Ta bort", 100, 500),
                    written("Ta bort", 100, 540), [written("998 kr", 712, 200), written("Läs mer", 762, 200)].concat(), written("Läs mer", 762, 290),
                    written("Bo Strand", 400, 600), written("Välj", 400, 640), written("Karin Ek", 600, 600), written("Spara som", 740, 400),
                ],
                wants: vec![
                    finds("Visa allt", (140, 420), [100, 400, 72, 14]),
                    not_there(finds("Visa allt", (430, 407), second)),
                    Want { exact: true, ..finds("Visa allt", (430, 407), second) },
                    not_there(finds("Läs mer", (790, 207), [762, 200, 53, 14])),
                    // The blue button beside “Spara som” can't be read.
                    not_there(finds("Spara", (740, 407), [640, 390, 80, 34])),
                    Want { exact: true, ..finds("Spara som", (760, 407), [740, 400, 69, 14]) },
                    not_there(finds("Ta bort", (330, 507), NOWHERE)),
                    // The one on her card can't be read, and one that can is on another.
                    not_there(finds_beside("Välj", "Karin Ek", (520, 620), [600, 640, 32, 14])),
                    finds_beside("Välj", "Bo Strand", (430, 650), [400, 640, 32, 14]),
                    // Below both of them there may be a third one, that nobody can read.
                    finds("Ta bort", (130, 565), [100, 540, 56, 14]),
                    not_there(finds("Ta bort", (130, 600), NOWHERE)),
                    not_there(finds("Ta bort", (130, 670), NOWHERE)),
                ],
            }
        }
        // A button that says the same on every row. One of them can't be read, and the AI points a little
        // beside it.
        "the_same_on_every_row" => {
            let ok = |n: i32| [600, 200 + 40 * n, 20, 14];
            let row = |n: i32| [written("Anna Lind", 100, 200 + 40 * n), written(if n == 3 { NOBODY_READS } else { "OK" }, 600, 200 + 40 * n)];
            Scene {
                windows: one("SunAwtFrame", vec![]),
                written: (0..6).flat_map(row).collect(),
                wants: vec![
                    finds("OK", (650, 288), ok(2)),
                    finds("OK", (650, 302), ok(2)),
                    not_there(finds("OK", (650, 327), ok(3))),
                    not_there(finds("OK", (650, 336), ok(3))),
                    finds("OK", (650, 366), ok(4)),
                    Want { exact: true, ..finds("OK", (610, 367), ok(4)) },
                ],
            }
        }
        // Things to buy in an app that draws all of it by itself. Of the first four buttons, one can
        // only be read closely and one not at all. The last two are closer to each other, and nobody
        // can read the first of those. Above them is a picture with a name below it.
        "buttons_in_colors" => {
            let buy = |n: i32| [620, if n < 4 { 210 + 60 * n } else { 364 + 34 * n }, 24, 14];
            let things = ["Lampa", "Matta", "Stol", "Soffa", "Hylla", "Spegel"].iter().zip(["Köp", "~Köp", NOBODY_READS, "Köp", NOBODY_READS, "Köp"]).enumerate();
            let row = |(i, (name, button)): (usize, (&&str, &str))| {
                let [left, top, width, height] = buy(i as i32);
                [written(name, 100, top), vec![Word { text: button.into(), rect: RECT { left, top, right: left + width, bottom: top + height } }]]
            };
            let picture = vec![Word { text: NOBODY_READS.into(), rect: RECT { left: 100, top: 90, right: 164, bottom: 154 } }];
            Scene {
                windows: one("A game", vec![]),
                written: things.flat_map(row).chain([picture, written("Karin Ek", 100, 160)]).collect(),
                wants: vec![
                    finds("Köp", (632, 217), buy(0)),
                    finds("Köp", (632, 277), buy(1)),
                    finds_beside("Köp", "Matta", (632, 277), buy(1)),
                    not_there(finds("Köp", (632, 337), buy(2))),
                    not_there(finds_beside("Köp", "Stol", (632, 337), buy(2))),
                    not_there(Want { exact: true, ..finds("Köp", (632, 507), buy(4)) }),
                    not_there(finds_beside("Köp", "Hylla", (632, 507), buy(4))),
                    not_there(Want { exact: true, ..finds_beside("Köp", "Hylla", (632, 507), buy(4)) }),
                    finds("Karin Ek", (132, 122), [100, 160, 69, 14]),
                ],
            }
        }
        // Reports in an app that draws all of it by itself. The words on the first button can't be read,
        // and the second name begins in the same way.
        "names_alike_that_are_drawn" => {
            let row = |(i, (name, button)): (usize, &(&str, &str))| [written(name, 100, 213 + 34 * i as i32), written(button, 608, 213 + 34 * i as i32)];
            let first = [("Rapport", ""), ("Rapport 2026", "Visa"), ("Rapport 2026 (2)", "Visa"), ("Protokoll mars", ""), ("Protokoll maj", "Visa")];
            // Here, a part of the name hasn't been read, and then all of it.
            let then = [("Anteckning m", "Visa"), ("Anteckning maj", "Visa"), ("", ""), ("Faktura 7 (2)", "")];
            Scene {
                windows: one("A game", vec![]),
                written: first.iter().chain(&then).enumerate().flat_map(row).collect(),
                wants: vec![
                    not_there(finds_beside("Visa", "Rapport", (620, 220), [600, 205, 60, 30])),
                    not_there(finds_beside("Visa", "Rapport", (620, 236), [600, 205, 60, 30])),
                    finds_beside("Visa", "Rapport 2026", (620, 254), [600, 239, 60, 30]),
                    // One row too far down, at the one that says more.
                    finds("Rapport 2026", (140, 288), [100, 247, 96, 14]),
                    finds("Rapport 2026 (2)", (140, 254), [100, 281, 122, 14]),
                    // Two letters may be read wrong in a word that long, but both of them are there.
                    not_there(finds_beside("Visa", "Protokoll mars", (620, 322), [600, 307, 60, 30])),
                    not_there(finds("Protokoll maj", (140, 322), [100, 349, 112, 14])),
                    finds("Protokoll maj", (140, 356), [100, 349, 112, 14]),
                    Want { exact: true, ..finds("Protokoll maj", (140, 356), [100, 349, 112, 14]) },
                    not_there(finds_beside("Visa", "Anteckning mars", (620, 390), [600, 375, 60, 30])),
                    not_there(finds("Faktura 7", (140, 458), NOWHERE)),
                    finds("Faktura 7", (140, 492), [100, 485, 93, 14]),
                ],
            }
        }
        "a_name_beside_a_longer_one" => Scene {
            windows: one("SunAwtFrame", vec![]),
            written: vec![written("Spara som", 300, 610), written("=Spara", 420, 610), written("Avbryt", 520, 610)],
            wants: vec![is_seen("Spara", (400, 400), [400, 600, 80, 40]), finds("Spara", (440, 618), [400, 600, 80, 40])],
        },
        // The AI only says the first words of a link in the middle of a text. Many pages tell that such a
        // link is a text.
        "a_link_in_a_text" => {
            let (link, own) = ([180, 300, 330, 20], [180, 400, 330, 20]);
            let row = |kind: UIA_CONTROLTYPE_ID, [left, top, wide, high]: Place| {
                [text("Läs", [left - 30, top, 26, 20]), thing(kind, "de fullständiga villkoren för köp", [left, top, wide, high], vec![]), text("innan du går vidare", [left + wide + 4, top, 130, 20])]
            };
            Scene {
                windows: one(BROWSER, vec![page([row(UIA_HyperlinkControlTypeId, link), row(UIA_TextControlTypeId, own)].concat())]),
                written: [303, 403].map(|top| written("Läs de fullständiga villkoren för köp innan du går vidare", 150, top)).to_vec(),
                wants: vec![
                    finds("de fullständiga villkoren", (300, 310), link),
                    finds("villkoren", (320, 308), link),
                    finds("de fullständiga villkoren för köp", (300, 310), link),
                    finds("de fullständiga villkoren", (300, 410), own),
                    finds("villkoren", (320, 408), own),
                    // It points at another word of it.
                    finds("villkoren", (400, 410), own),
                    // Or at the text beside it.
                    not_there(finds("villkoren", (560, 410), own)),
                ],
            }
        }
        "a_picture_with_more_in_its_name" => {
            let pencil = [400, 200, 32, 32];
            Scene {
                windows: one(BROWSER, vec![page(vec![button("Redigera profilen", pencil), text("Här kan du redigera dina uppgifter", [300, 330, 280, 20])])]),
                written: vec![written(NOBODY_READS, 406, 206), written("Här kan du redigera dina uppgifter", 300, 333)],
                wants: vec![finds("Redigera", (416, 216), pencil), finds("Redigera", (420, 212), pencil)],
            }
        }
        // Customers in a program that is too slow to tell what is in it, with a button on every row that
        // says the same. The AI may point one row wrong. On the last row nobody can read the name.
        "slow_buttons" => {
            let names = ["Anna Lind", "Karin Ek", "Omar Haddad", "", "Lars Nyman", "Petra Sund"];
            let (edit, bin) = (|n: usize| [600, 205 + 40 * n as i32, 80, 30], |n: usize| [720, 205 + 40 * n as i32, 30, 30]);
            let row = |(i, name): (usize, &&str)| [written(name, 100, 213 + 40 * i as i32), written(if i < 5 { "Redigera" } else { NOBODY_READS }, 608, 213 + 40 * i as i32)];
            let reads = |want: Want| Want { only_read: true, ..want };
            Scene {
                windows: one("WindowsForms10.Window.8.app.0", (0..6).flat_map(|n| [button("Redigera", edit(n)), button("Ta bort", bin(n))]).collect()),
                written: names.iter().enumerate().flat_map(row).collect(),
                wants: vec![
                    reads(finds_beside("Redigera", "Karin Ek", (640, 260), edit(1))),
                    reads(finds_beside("Redigera", "Karin Ek", (640, 300), edit(1))),
                    reads(finds_beside("Redigera", "Karin Ek", (640, 220), edit(1))),
                    // Nothing says that it's another one.
                    reads(finds_beside("Redigera", "Sven Ås", (640, 340), edit(3))),
                    // A bin has no words to read.
                    reads(finds_beside("Ta bort", "Karin Ek", (735, 260), bin(1))),
                    reads(not_there(finds_beside("Ta bort", "Karin Ek", (735, 300), bin(1)))),
                    // The button on her row can't be read, only the one that it points at.
                    reads(not_there(finds_beside("Redigera", "Petra Sund", (640, 380), edit(5)))),
                    reads(Want { exact: true, ..finds_beside("Redigera", "Karin Ek", (640, 260), edit(1)) }),
                ],
            }
        }
        // Files in a program that is too slow to tell what is in it, with a bin without a name on each row.
        "slow_bins" => {
            let names = ["Budget 2025", "Budget 2026", "Budget 2027", "Protokoll", "Faktura 1024", "Faktura 1025"];
            let bin = |n: usize| [720, 205 + 40 * n as i32, 30, 30];
            let reads = |beside, y| Want { only_read: true, ..not_there(finds_beside("papperskorg", beside, (735, y), bin(2))) };
            Scene {
                windows: one("WindowsForms10.Window.8.app.0", (0..6).map(|n| button("", bin(n))).collect()),
                written: names.iter().enumerate().map(|(i, name)| written(name, 100, 213 + 40 * i as i32)).collect(),
                wants: vec![reads("Budget 2027", 300), reads("Budget 2027", 260), reads("Budget 2027", 380), reads("Sven Ås", 300)],
            }
        }
        // The AI only says “the box”, and the name on the row tells which one.
        "slow_boxes" => {
            let tick = |n: i32| [60, 212 + 40 * n, 16, 16];
            let reads = |want: Want| Want { only_read: true, ..want };
            let names = ["Anna Lind", "Karin Ek", "Omar Haddad", "Lars Nyman"];
            Scene {
                windows: one("WindowsForms10.Window.8.app.0", (0..4).map(|n| thing(UIA_CheckBoxControlTypeId, "", tick(n), vec![])).collect()),
                written: names.iter().enumerate().map(|(i, name)| written(name, 100, 213 + 40 * i as i32)).collect(),
                wants: vec![
                    reads(finds_beside("kryssrutan", "Karin Ek", (68, 260), tick(1))),
                    // One row too far down.
                    reads(not_there(finds_beside("kryssrutan", "Karin Ek", (68, 300), tick(1)))),
                    // After a closer look, it's the one that the AI points at.
                    reads(Want { exact: true, ..finds_beside("kryssrutan", "Karin Ek", (68, 300), tick(2)) }),
                    // Nobody can read that name, and nothing says that it's another one.
                    reads(finds_beside("kryssrutan", "Sven Ås", (68, 340), tick(3))),
                ],
            }
        }
        // Explorer on a slow server. A cell isn't a field that the row above says what it's for.
        "slow_files" => {
            let Scene { windows, written, .. } = scene("files");
            let row = |n: i32| [200, 200 + 24 * n, 700, 24];
            let reads = |want: Want| Want { only_read: true, ..want };
            Scene {
                windows,
                written,
                wants: vec![
                    reads(finds("budget", (260, 212), row(0))),
                    reads(finds("budget", (260, 236), row(0))),
                    reads(finds("rapport", (260, 212), row(1))),
                    reads(finds("semester", (260, 236), row(2))),
                ],
            }
        }
        // Reports with a box each, in a program that is too slow to tell what is in it. One name begins
        // like another one.
        "slow_reports" => {
            let tick = |n: i32| [60, 212 + 34 * n, 16, 16];
            let reads = |want: Want| Want { only_read: true, ..want };
            Scene {
                windows: one("WindowsForms10.Window.8.app.0", (0..3).map(|n| thing(UIA_CheckBoxControlTypeId, "", tick(n), vec![])).collect()),
                written: ["Budget", "Rapport", "Rapport 2026"].iter().enumerate().map(|(i, name)| written(name, 84, 213 + 34 * i as i32)).collect(),
                wants: vec![
                    reads(finds("checkbox Rapport", (68, 254), tick(1))),
                    reads(finds("Rapport 2026", (68, 288), tick(2))),
                    // One row too far down.
                    reads(not_there(finds("checkbox Rapport", (68, 288), tick(1)))),
                    reads(not_there(finds("Rapport", (68, 288), tick(1)))),
                    // After a closer look, it's the one that the AI points at.
                    reads(Want { exact: true, ..finds("Rapport", (68, 288), tick(2)) }),
                    reads(Want { exact: true, ..finds("checkbox Rapport", (68, 288), tick(2)) }),
                ],
            }
        }
        // A menu on a page where something has come up before it, so that all of it has moved to the
        // right. The browser still tells the old place, where another link is now.
        "a_link_that_has_moved" => Scene {
            windows: one(BROWSER, vec![page(vec![thing(UIA_HyperlinkControlTypeId, "Nästa", [300, 200, 50, 20], vec![])])]),
            written: vec![written("Nyheter", 292, 203), written("Nästa", 356, 203)],
            wants: vec![finds("Nästa", (376, 210), [350, 200, 50, 20])],
        },
        // An older list with room for two rows.
        "a_low_list" => Scene {
            windows: vec![Window { class: LIST_BOX, place: [20, 100, 300, 72], things: vec![] }],
            written: vec![],
            wants: vec![scrolls("Malmö", (170, 130), [20, 100, 300, 72])],
        },
        // A button in a color where the word is easy to miss, and the same word in an advert below it.
        "a_word_that_is_missed" => Scene {
            windows: one(BROWSER, vec![page(vec![button("Köp", [600, 200, 80, 36])])]),
            written: vec![written("~Köp", 628, 211), written("Köp", 628, 300)],
            wants: vec![finds("Köp", (640, 246), [600, 200, 80, 36])],
        },
        // Someone may well write the name with small letters.
        "a_list_that_makes_its_rows" => Scene {
            windows: one("HwndWrapper[A program]", vec![Thing { rows: Rows::Made, ..towns("Orter", [20, 100, 300, 240], 0) }]),
            written: vec![],
            wants: vec![
                scrolls("Umeå", (170, 225), [20, 196, 300, 36]),
                scrolls("arboga", (170, 225), [20, 100, 300, 36]),
                not_there(scrolls("Stockholm", (170, 225), NOWHERE)),
            ],
        },
        // The heading of the page has the town in it, too. And a sheet lies over the page, with the
        // same word in a cell.
        "list_behind" => {
            let heading = "Butiker från Örebro till Kiruna";
            let list = towns("Orter", [20, 200, 300, 240], 0);
            let (in_it, then) = ([116, 108, 52, 14], [20, 368, 300, 36]);
            let sheet = Window { class: "XLMAIN", place: [500, 0, 500, 700], things: vec![thing(UIA_DataItemControlTypeId, "Örebro", [600, 200, 120, 24], vec![])] };
            let mut windows = one(BROWSER, vec![page(vec![text(heading, [20, 100, 300, 30]), list])]);
            windows.push(sheet);
            Scene {
                windows,
                written: vec![written(heading, 20, 108), written("Arboga", 30, 211), written("Örebro", 610, 205)],
                wants: vec![
                    is_seen("Örebro", (170, 290), in_it),
                    is_seen("Örebro", (650, 290), [600, 200, 120, 24]),
                    not_there(in_the_list("Örebro", (170, 290), NOWHERE)),
                    scrolls("Örebro", (170, 290), then),
                    is_seen("Örebro", (170, 290), then),
                ],
            }
        }
        // From where, and to where. The first list has been scrolled to its end.
        "two_lists" => {
            let (from, to) = ([20, 268, 300, 36], [500, 268, 300, 36]);
            Scene {
                windows: one(BROWSER, vec![page(vec![towns("Från", [20, 100, 300, 240], 192), towns("Till", [500, 100, 300, 240], 0)])]),
                // The last rows that show haven't got their words yet.
                written: (0..3).map(|i| written(TOWNS[i], 520, 110 + 36 * i as i32)).collect(),
                wants: vec![
                    is_seen("Örebro", (650, 225), from),
                    in_the_list("Örebro", (170, 225), from),
                    not_there(in_the_list("Örebro", (650, 225), NOWHERE)),
                    scrolls("Örebro", (650, 225), to),
                    in_the_list("Örebro", (650, 225), to),
                ],
            }
        }
        // All rows can be seen but for two pixels, and the page that they are on goes on for long.
        "a_full_box" => Scene {
            windows: one(BROWSER, vec![page(vec![towns("Orter", [20, 100, 300, 430], 0), text("Kontakt", [20, 2800, 80, 20])])]),
            written: vec![],
            wants: vec![in_the_list("Örebro", (170, 225), [20, 460, 300, 36])],
        },
        // Rows that are only text, and links far down on the page. One has the name of a town.
        "text_rows" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 100 + 36 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [20, top, 300, 36], vec![text(name, [40, top + 10, 90, 16])])
            };
            let link = |name: &str, left: i32| thing(UIA_HyperlinkControlTypeId, name, [left, 2800, 80, 20], vec![]);
            let list = thing(UIA_ListControlTypeId, "Orter", [20, 100, 300, 240], TOWNS.iter().enumerate().map(row).collect());
            Scene {
                windows: one(BROWSER, vec![page(vec![list, link("Örebro", 100), link("Kontakt", 300)])]),
                written: vec![],
                wants: vec![
                    scrolls("Örebro", (170, 225), [40, 278, 90, 16]),
                    // Someone who clicks on a row that isn't there doesn't mean the end of the page.
                    not_there(Want { list: true, ..scrolls("Kontakt", (170, 225), NOWHERE) }),
                    scrolls("Kontakt", (170, 225), [300, 680, 80, 20]),
                ],
            }
        }
        // Every row has the same word, and its name twice.
        // Someone says “klicka på …” and still talks, so no AI has said where it is.
        "the_only_one" => {
            let alone = |words: &'static str, right: Place| Want { at: None, alone: true, ..finds(words, (0, 0), right) };
            let never = |words: &'static str| not_there(alone(words, NOWHERE));
            let link = |name: &str, place: Place| thing(UIA_HyperlinkControlTypeId, name, place, vec![text(name, place)]);
            let mut things = corner(1000, 0);
            things.push(page(vec![
                link("Kunder", [20, 100, 80, 24]), link("Läs mer", [20, 140, 80, 24]), link("Inkorg (3)", [20, 180, 90, 24]),
                button("Spara", [300, 100, 90, 32]), button("Spara som…", [400, 100, 110, 32]),
                button("Redigera", [300, 200, 90, 32]), button("Redigera", [300, 240, 90, 32]),
                in_grey(button("Nästa", [300, 300, 90, 32])),
                thing(UIA_CheckBoxControlTypeId, "Nyhetsbrev", [300, 400, 120, 20], vec![]),
                thing(UIA_EditControlTypeId, "Rubrik", [300, 440, 200, 30], vec![]),
                text("Fakturor", [20, 400, 90, 20]), button("×", [700, 100, 26, 26]),
                thing(UIA_TabItemControlTypeId, "Infoga", [500, 300, 80, 30], vec![]),
            ]));
            Scene {
                windows: one(BROWSER, things),
                written: vec![written("Fakturor", 20, 400), written("Rapporter", 20, 500)],
                wants: vec![
                    alone("kunder", [20, 100, 80, 24]), alone("läs mer", [20, 140, 80, 24]), alone("inkorg", [20, 180, 90, 24]), alone("fliken infoga", [500, 300, 80, 30]),
                    // They may be about to say “som”, it's on two rows, or it's nothing that can be clicked for sure.
                    never("spara"), never("redigera"), never("nyhetsbrev"), never("rubrik"), never("fakturor"), never("rapporter"), never("stäng"), never("krysset"),
                    // It's only like that, or a part of it.
                    never("kunde"), never("kunder i norr"), never("mer"),
                    // The app says that it's grey, and Glide leaves that alone.
                    alone("nästa", [300, 300, 90, 32]),
                ],
            }
        }
        // Another window of the same app has one, too, and a menu lies over the button.
        "the_only_one_in_a_menu" => {
            let alone = |words: &'static str, right: Place| Want { at: None, alone: true, ..finds(words, (0, 0), right) };
            Scene {
                windows: vec![
                    Window { class: BROWSER, place: [0, 0, 1000, 700], things: vec![button("Visa", [20, 20, 80, 30]), button("Hjälp", [120, 60, 80, 30]), button("Arkiv", [600, 20, 80, 30])] },
                    Window { class: "#32768 made up", place: [100, 50, 200, 200], things: vec![thing(UIA_MenuItemControlTypeId, "Zooma in", [100, 60, 200, 30], vec![]), thing(UIA_MenuItemControlTypeId, "Visa", [100, 100, 200, 30], vec![])] },
                ],
                written: vec![],
                wants: vec![alone("zooma in", [100, 60, 200, 30]), alone("arkiv", [600, 20, 80, 30]), not_there(alone("visa", NOWHERE)), not_there(alone("hjälp", NOWHERE))],
            }
        }
        "bills" => {
            let row = |i: i32| {
                let name = if i == 470 { "Betalda".to_string() } else { format!("Faktura {}", 1001 + i) };
                let place = [20, 100 + 36 * i, 300, 36];
                thing(UIA_ListItemControlTypeId, &name, place, vec![text(&name, [40, place[1] + 10, 90, 16])])
            };
            Scene {
                windows: one(BROWSER, vec![page(vec![thing(UIA_ListControlTypeId, "Fakturor", [20, 100, 300, 240], (0..500).map(row).collect())])]),
                written: vec![],
                wants: vec![
                    scrolls("Faktura 1450", (170, 225), [20, 140, 300, 36]),
                    scrolls("Betalda (12)", (170, 225), [20, 140, 300, 36]),
                    not_there(scrolls("Faktura 2450", (170, 225), NOWHERE)),
                ],
            }
        }
        // One link is a pixel wide, for those who can't see. The other ends up under a question about
        // cookies, which lies over the end of the page.
        "under_cookies" => {
            let link = |name: &str, place: Place| thing(UIA_HyperlinkControlTypeId, name, place, vec![]);
            let cookies = thing(UIA_GroupControlTypeId, "", [0, 560, 1000, 140], vec![text("Vi använder kakor", [100, 600, 200, 20])]);
            Scene {
                windows: one(BROWSER, vec![
                    page(vec![link("Recensioner", [500, 900, 1, 1]), link("Recensioner", [100, 1500, 90, 20]), link("Leverans", [100, 2800, 90, 20])]),
                    cookies,
                ]),
                written: vec![],
                wants: vec![scrolls("Recensioner", (300, 300), [100, 120, 90, 20]), not_there(scrolls("Leverans", (300, 300), NOWHERE))],
            }
        }
        // Menus that slide in from the side, with the same link in them. No scrolling brings them in.
        "hidden_menus" => {
            let menu = |top: i32| thing(UIA_ListControlTypeId, "Meny", [20, top, 300, 40], vec![thing(UIA_ListItemControlTypeId, "Kontakt", [-9000, top + 200, 300, 36], vec![])]);
            Scene {
                windows: one(BROWSER, vec![page(vec![menu(100), menu(200), menu(300)])]),
                written: vec![],
                wants: vec![Want { at_once: false, ..scrolls("Kontakt", (170, 225), NOWHERE) }],
            }
        }
        // An arrow that is called something else than the AI says, and links that are on a row each.
        "arrow" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 420 + 40 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [20, top, 900, 40], vec![thing(UIA_HyperlinkControlTypeId, name, [40, top + 10, 90, 20], vec![])])
            };
            let list = thing(UIA_ListControlTypeId, "Orter", [20, 420, 900, 200], ["Kiruna", "Luleå", "Skövde"].iter().enumerate().map(row).collect());
            Scene {
                windows: one(BROWSER, vec![page(vec![button("Visa nästa bild", [900, 240, 40, 40]), list])]),
                written: vec![],
                wants: vec![never_beside("Nästa", (920, 260), NOWHERE), never_beside("Örebro", (80, 480), NOWHERE)],
            }
        }
        "simple" => Scene {
            windows: one(EXPLORER, vec![button("Spara", [100, 100, 80, 30]), button("Avbryt", [200, 100, 80, 30])]),
            written: vec![written("Skicka", 500, 500)],
            wants: vec![
                finds("Spara", (140, 115), [100, 100, 80, 30]),
                // Right in height and too far to the side, as an AI often is.
                finds("Spara", (240, 115), [100, 100, 80, 30]),
                finds("Skicka", (540, 520), [500, 500, 48, 14]),
                never_beside("Öppna", (240, 115), NOWHERE),
            ],
        },
        // A browser with a message at the top of a page. The cross on it is the one meant, and
        // the browser's own closes everything.
        "banner" | "banner_without_names" | "banner_in_words" => {
            let own = [954, 0, 46, 36];
            let of_the_tab = [222, 8, 20, 20];
            let mut things = vec![
                thing(UIA_TabItemControlTypeId, "Nyheter", [10, 0, 240, 36], vec![button("Stäng", of_the_tab)]),
                thing(UIA_EditControlTypeId, "Adress- och sökfält", [240, 40, 500, 36], vec![]),
            ];
            things.extend(corner(1000, 0));
            let cross = [900, 110, 26, 26];
            let (inside, wants) = match name {
                "banner" => (button("Stäng meddelandet", cross), vec![
                    finds("X", (913, 123), cross),
                    finds("X", (880, 126), cross),
                    finds("krysset", (880, 126), cross),
                    finds("Stäng", (880, 126), cross),
                    finds("X", (970, 18), own),
                    finds("Stäng", (940, 18), own),
                    finds("X", (230, 18), of_the_tab),
                ]),
                "banner_without_names" => (button("", cross), vec![
                    never_beside("X", (913, 123), cross),
                    never_beside("X", (880, 126), cross),
                    Want { exact: true, ..finds("X", (913, 123), cross) },
                ]),
                _ => (text("Stäng", [880, 120, 48, 18]), vec![finds("Stäng", (900, 128), [880, 120, 48, 18])]),
            };
            things.push(page(vec![thing(UIA_GroupControlTypeId, "", [0, 80, 1000, 160], vec![inside])]));
            let written = if name == "banner_in_words" { vec![written("Stäng", 882, 122)] } else { vec![] };
            Scene { windows: one(BROWSER, things), written, wants }
        }
        // An app without tabs. The only thing called just “Stäng” is the window's own cross.
        "panel" => {
            let mut things = corner(1000, 0);
            things.push(page(vec![button("Stäng detaljer", [700, 300, 26, 26]), button("Spara", [600, 450, 90, 32])]));
            let anywhere = |words| Want { at: None, ..never_beside(words, (0, 0), [700, 300, 26, 26]) };
            Scene {
                windows: one(BROWSER, things),
                written: vec![written("Spara", 625, 459)],
                wants: vec![finds("X", (713, 313), [700, 300, 26, 26]), anywhere("X"), anywhere("krysset"), anywhere("Stäng")],
            }
        }
        // An older program that fills the screen. Its own cross is 48 × 23, and the panel has
        // one without a name.
        "classic" => {
            let mut things = vec![button("Minimera", [857, 0, 48, 23]), button("Återställ nedåt", [905, 0, 47, 23]), button("Stäng", [952, 0, 48, 23])];
            things.extend([button("", [700, 300, 20, 20]), button("Spara", [600, 450, 90, 32])]);
            let anywhere = |words| Want { at: None, ..never_beside(words, (0, 0), [700, 300, 20, 20]) };
            Scene {
                windows: one("Notepad++", things),
                written: vec![written("Spara", 625, 459)],
                wants: vec![never_beside("Stäng", (710, 310), [700, 300, 20, 20]), anywhere("X"), anywhere("krysset"), anywhere("Stäng")],
            }
        }
        // A panel right below the window's own cross, with one that has no name.
        "close_below" => {
            let mut things = vec![button("Minimera", [862, 0, 46, 30]), button("Återställ", [908, 0, 46, 30]), button("Stäng", [954, 0, 46, 30])];
            things.push(button("", [940, 34, 26, 26]));
            let panels = [940, 34, 26, 26];
            Scene {
                windows: one(EXPLORER, things),
                written: vec![],
                wants: ["X", "krysset", "Stäng"]
                    .into_iter()
                    .flat_map(|words| [never_beside(words, (953, 47), panels), never_beside(words, (920, 50), panels), finds(words, (975, 14), [954, 0, 46, 30])])
                    .collect(),
            }
        }
        // A switch to the right of its own words, as in most settings. Both have the name.
        "switches" => {
            let (dark, sound) = ([500, 415, 50, 30], [500, 475, 50, 30]);
            let row = |name: &str, top: i32, switch: Place| {
                thing(UIA_GroupControlTypeId, "", [200, top, 380, 60], vec![text(name, [220, top + 20, 90, 20]), button(name, switch)])
            };
            Scene {
                windows: one(BROWSER, vec![page(vec![row("Mörkt läge", 400, dark), row("Ljud", 460, sound)])]),
                written: vec![written("Mörkt läge", 220, 422), written("Ljud", 220, 482)],
                wants: vec![finds("Mörkt läge", (265, 430), dark), finds("Mörkt läge", (525, 430), dark), finds("Ljud", (240, 490), sound)],
            }
        }
        // Switches to the left of their words, below them and far to the right. All have the
        // name, too.
        "switches_left" => {
            let (letter, updates, sound) = ([600, 200, 44, 24], [600, 330, 44, 24], [900, 420, 44, 24]);
            Scene {
                windows: one(EXPLORER, vec![
                    button("Nyhetsbrev", letter), text("Nyhetsbrev", [660, 203, 80, 18]),
                    text("Automatiska uppdateringar", [600, 300, 205, 18]), button("Automatiska uppdateringar", updates),
                    text("Ljud", [600, 423, 32, 18]), button("Ljud", sound),
                ]),
                written: vec![written("Nyhetsbrev", 660, 205), written("Automatiska uppdateringar", 600, 302), written("Ljud", 600, 425)],
                wants: vec![finds("Nyhetsbrev", (700, 212), letter), finds("Automatiska uppdateringar", (700, 309), updates), finds("Ljud", (616, 432), sound)],
            }
        }
        // The links in a menu reach almost to the words in the list beside it.
        "menu_beside" => {
            let row = |name: &str, top: i32| thing(UIA_ListItemControlTypeId, "", [340, top, 620, 48], vec![text(name, [360, top + 14, 70, 20])]);
            let link = |name: &str, top: i32| thing(UIA_HyperlinkControlTypeId, name, [20, top, 312, 40], vec![text(name, [40, top + 10, 70, 20])]);
            let things = vec![link("Hem", 200), link("Bilder", 248), link("Musik", 296), row("Arkiv", 200), row("Bilder", 248), row("Recept", 296)];
            Scene {
                windows: one(BROWSER, vec![page(things)]),
                written: vec![written("Bilder", 40, 260), written("Bilder", 360, 264), written("Arkiv", 360, 216), written("Recept", 360, 312)],
                wants: vec![finds("Bilder", (390, 272), [340, 248, 620, 48]), finds("Bilder", (90, 266), [20, 248, 312, 40])],
            }
        }
        // A box to tick and a field without a name, right beside buttons and below a menu. Every
        // button has its words as a text of its own, as in many programs.
        "toolbar" => {
            let with_words = |kind, name: &str, place: Place| {
                let [left, top, width, height] = place;
                thing(kind, name, place, vec![text(name, [left + 8, top + 5, width - 16, height - 10])])
            };
            let (file, save, all, field) = ([10, 40, 50, 24], [100, 70, 80, 28], [184, 70, 70, 28], [260, 70, 160, 28]);
            Scene {
                windows: one("HwndWrapper", vec![
                    with_words(UIA_MenuItemControlTypeId, "Arkiv", file),
                    with_words(UIA_ButtonControlTypeId, "Spara som", save),
                    with_words(UIA_CheckBoxControlTypeId, "Visa alla", all),
                    thing(UIA_EditControlTypeId, "", field, vec![]),
                    text("Sök kund", [260, 102, 80, 16]),
                    text("Rabatt", [430, 76, 50, 16]),
                ]),
                written: vec![],
                wants: vec![
                    // On the box, on the field and between them.
                    never_beside("Spara som", (200, 84), save),
                    never_beside("Visa alla", (270, 86), all),
                    never_beside("Arkiv", (270, 76), file),
                    finds("Visa alla", (210, 84), all),
                    finds("Spara som", (130, 84), save),
                    // The box has a name of its own, so the words are about something else.
                    never_beside("Rabatt", (210, 84), [430, 76, 50, 16]),
                    // Nothing else is called that, so it may be what the field is for.
                    finds("Kundnummer", (330, 84), field),
                ],
            }
        }
        // With 125 % in Windows, rows are rounded so that each one lies a little over the next.
        "touching_rows" => {
            let row = |name: &str, top: i32| {
                [
                    thing(UIA_CheckBoxControlTypeId, "", [20, top, 24, 24], vec![]),
                    thing(UIA_DataItemControlTypeId, name, [60, top, 260, 24], vec![]),
                    button("Redigera", [610, top, 80, 24]),
                ]
            };
            let (edit, tick) = (|n: i32| [610, 200 + 22 * n, 80, 24], |n: i32| [20, 200 + 22 * n, 24, 24]);
            Scene {
                windows: one("HwndWrapper", [row("Anna Lind", 200), row("Karin Ek", 222), row("Omar Haddad", 244)].concat()),
                written: vec![],
                wants: vec![
                    finds_beside("Redigera", "Karin Ek", (650, 235), edit(1)),
                    finds_beside("Redigera", "Karin Ek", (650, 210), edit(1)),
                    finds_beside("Redigera", "Karin Ek", (650, 256), edit(1)),
                    finds_beside("Redigera", "Karin Ek", (740, 256), edit(1)),
                    finds_beside("checkbox", "Karin Ek", (32, 256), tick(1)),
                    finds_beside("checkbox", "Omar Haddad", (60, 236), tick(2)),
                    never_beside("Karin Ek", (32, 256), tick(1)),
                ],
            }
        }
        // A table where the names are links, with boxes that have none. Two names are alike.
        "linked_names" => {
            let row = |name: &str, top: i32| {
                [thing(UIA_CheckBoxControlTypeId, "", [60, top + 7, 16, 16], vec![]), thing(UIA_HyperlinkControlTypeId, name, [120, top + 5, 8 * name.len() as i32, 20], vec![])]
            };
            let tick = |n: i32| [60, 207 + 30 * n, 16, 16];
            Scene {
                windows: one(BROWSER, vec![page([row("faktura (2)", 200), row("faktura", 230), row("kvitto", 260), row("rapport", 560)].concat())]),
                written: vec![],
                wants: vec![
                    finds("faktura", (68, 245), tick(1)),
                    finds("checkbox faktura", (68, 245), tick(1)),
                    finds_beside("checkbox", "faktura", (68, 215), tick(1)),
                    finds_beside("checkbox", "faktura (2)", (68, 245), tick(0)),
                    // The link itself.
                    finds("kvitto", (140, 275), [120, 265, 48, 20]),
                    // Far down, so it's hardly the one.
                    never_beside("checkbox rapport", (68, 215), [60, 567, 16, 16]),
                    Want { at_once: false, ..finds_beside("checkbox", "rapport", (68, 300), NOWHERE) },
                    // It can't be found, so only a box that the AI points right at is surely meant.
                    finds_beside("checkbox", "Faktura nr 3", (68, 245), tick(1)),
                    Want { at_once: false, ..finds_beside("checkbox", "Faktura nr 3", (84, 245), NOWHERE) },
                ],
            }
        }
        // Folders to the left, and a table with boxes at the same height as them.
        "two_panels" => {
            let folder = |name: &str, top: i32| thing(UIA_TreeItemControlTypeId, name, [20, top, 160, 28], vec![text(name, [40, top + 5, 80, 18])]);
            let row = |name: &str, top: i32| {
                [thing(UIA_CheckBoxControlTypeId, "", [250, top + 6, 16, 16], vec![]), text(name, [300, top + 5, 90, 18])]
            };
            let mut things = vec![folder("Fakturor", 200), folder("Kvitton", 228), folder("Personal", 256)];
            things.extend([row("Anna Lind", 200), row("Karin Ek", 228), row("Omar Haddad", 256)].concat());
            let (personal, karin) = ([20, 256, 160, 28], [250, 234, 16, 16]);
            Scene {
                windows: one("HwndWrapper", things),
                written: vec![],
                wants: vec![
                    // It points at a box by mistake, in another row and in the same one.
                    never_beside("Personal", (258, 214), personal),
                    finds("Personal", (100, 270), personal),
                    finds("Karin Ek", (258, 242), karin),
                    finds("checkbox Karin Ek", (258, 214), karin),
                    finds_beside("kryssrutan", "Karin Ek", (258, 270), karin),
                    Want { exact: true, ..finds("Karin Ek", (258, 242), karin) },
                    // After a closer look, it's the one that the AI points at.
                    Want { exact: true, ..finds_beside("checkbox", "Karin Ek", (258, 270), [250, 262, 16, 16]) },
                ],
            }
        }
        // A PC at the other end of a remote desktop. It tells nothing, but anyone can read it.
        "only_a_picture" => {
            let row = |name: &str, top: i32| [written(name, 40, top), written("Redigera", 800, top)];
            let edit = |n: i32| [800, 200 + 28 * n, 64, 14];
            let card = |city: &str, left: i32| [written(city, left, 400), written("Boka", left, 440)];
            Scene {
                windows: one("TscShellContainerClass", vec![]),
                written: [row("Anna Lind", 200), row("Karin Ek", 228), row("Omar Haddad", 256), card("Kiruna", 60), card("Umeå", 380), card("Lund", 700)].concat(),
                wants: vec![
                    finds("Redigera", (830, 235), edit(1)),
                    finds_beside("Redigera", "Karin Ek", (830, 235), edit(1)),
                    // One row off.
                    finds_beside("Redigera", "Karin Ek", (830, 263), edit(1)),
                    finds_beside("Redigera", "Omar Haddad", (830, 235), edit(2)),
                    finds_beside("Redigera", "Sven Ås", (830, 235), edit(1)),
                    Want { exact: true, ..finds_beside("Redigera", "Karin Ek", (830, 263), edit(2)) },
                    // Far to the side: the right one is just out of reach.
                    finds_beside("Boka", "Umeå", (600, 446), [380, 440, 32, 14]),
                    Want { at_once: false, ..finds_beside("Boka", "Kiruna", (400, 446), [60, 440, 32, 14]) },
                ],
            }
        }
        // Two small buttons close to each other, with the same name.
        "small_ones" => {
            let (left, right) = ([500, 300, 24, 24], [552, 300, 24, 24]);
            Scene {
                windows: one(EXPLORER, vec![button("Dela", left), button("Dela", right)]),
                written: vec![],
                wants: vec![
                    never_beside("Dela", (537, 312), NOWHERE),
                    // After a closer look, the nearest one is meant.
                    Want { exact: true, ..finds("Dela", (530, 312), left) },
                    Want { exact: true, ..finds("Dela", (545, 312), right) },
                ],
            }
        }
        // A large card to choose, with a link in it, and a box with its words beside it.
        "choices" => {
            let (card, link, tick) = ([100, 200, 400, 100], [120, 260, 60, 20], [100, 400, 16, 16]);
            Scene {
                windows: one(BROWSER, vec![page(vec![
                    thing(UIA_RadioButtonControlTypeId, "Hemleverans, 49 kr", card, vec![
                        text("Hemleverans", [120, 220, 100, 20]),
                        thing(UIA_HyperlinkControlTypeId, "Läs mer", link, vec![]),
                    ]),
                    thing(UIA_CheckBoxControlTypeId, "Nyhetsbrev", tick, vec![]),
                    text("Nyhetsbrev", [124, 398, 90, 18]),
                ])]),
                written: vec![],
                wants: vec![
                    finds("Läs mer", (150, 270), link),
                    finds("Läs mer", (240, 274), link),
                    finds("Hemleverans", (400, 250), card),
                    finds("Hemleverans", (160, 230), card),
                    finds("Nyhetsbrev", (118, 408), tick),
                    finds("Nyhetsbrev", (90, 412), tick),
                ],
            }
        }
        // The box on a mail is called what it's for, and who it's from stands beside it.
        "mail" => {
            let row = |tick: &str, from: &str, top: i32| {
                thing(UIA_DataItemControlTypeId, &format!("{from}, Möte i morgon"), [200, top, 780, 40], vec![
                    thing(UIA_CheckBoxControlTypeId, tick, [212, top + 11, 18, 18], vec![]),
                    text(from, [290, top + 10, 90, 20]),
                    text("Möte i morgon", [480, top + 10, 120, 20]),
                ])
            };
            let (anna, tick) = ([200, 200, 780, 40], [212, 211, 18, 18]);
            Scene {
                windows: one(BROWSER, vec![page(vec![
                    row("Markera konversationen", "Anna Lind", 200),
                    row("Select", "Omar Haddad", 240),
                    // Others name it after the whole row.
                    row("Petra Sund, Möte i morgon, 10:30", "Petra Sund", 280),
                ])]),
                written: vec![],
                wants: vec![
                    finds("Petra Sund", (221, 300), [212, 291, 18, 18]),
                    finds("Anna Lind", (221, 220), tick),
                    finds("Omar Haddad", (221, 260), [212, 251, 18, 18]),
                    finds("checkbox Anna Lind", (221, 220), tick),
                    finds("Anna Lind", (330, 220), anna),
                ],
            }
        }
        // Two fields on every row. Only the first one has a name, and it's the same on all.
        "order" => {
            let field = |name: &str, left: i32, top: i32| thing(UIA_EditControlTypeId, name, [left, top + 2, 80, 26], vec![]);
            let row = |name: &str, top: i32| [text(name, [40, top + 6, 90, 18]), field("Antal", 300, top), field("", 420, top)];
            let (amount, note) = (|n: i32| [300, 202 + 30 * n, 80, 26], |n: i32| [420, 202 + 30 * n, 80, 26]);
            Scene {
                windows: one(BROWSER, vec![page([row("Äpplen", 200), row("Päron", 230), row("Bananer", 260)].concat())]),
                written: vec![],
                wants: vec![
                    finds_beside("Antal", "Päron", (340, 246), amount(1)),
                    finds_beside("Antal", "Päron", (340, 274), amount(1)),
                    finds_beside("Antal", "Bananer", (340, 246), amount(2)),
                    finds_beside("Anteckning", "Päron", (460, 246), note(1)),
                    // One row off, and the field has no name to go by.
                    Want { at_once: false, ..finds_beside("Anteckning", "Päron", (460, 274), note(1)) },
                    Want { exact: true, ..finds_beside("Anteckning", "Päron", (460, 246), note(1)) },
                ],
            }
        }
        // An app that is too slow to tell what is in it. Only what is at the place is known.
        "slow" => {
            let row = |name: &str, top: i32| vec![text(name, [60, top + 5, 90, 18]), button("Redigera", [610, top + 2, 80, 24])];
            let mut things = [row("Anna Lind", 200), row("Karin Ek", 228), row("Omar Haddad", 256)].concat();
            things.push(text(SLOW, [20, 600, 60, 20]));
            Scene {
                windows: one("HwndWrapper", things),
                written: vec![],
                wants: vec![Want { at_once: false, ..finds_beside("Redigera", "Karin Ek", (650, 270), [610, 230, 80, 24]) }],
            }
        }
        // A list in an older program, such as 7-Zip. There, a row is only chosen by its name.
        "old_list" => {
            let row = |name: &str, top: i32| {
                let column = |kind, name: &str, left: i32, width: i32| thing(kind, name, [left, top, width, 24], vec![]);
                thing(UIA_ListItemControlTypeId, name, [100, top, 700, 24], vec![
                    column(UIA_EditControlTypeId, name, 104, 9 * name.len() as i32),
                    column(UIA_TextControlTypeId, "", 260, 100),
                    column(UIA_TextControlTypeId, "2026-12-10 13:37", 360, 140),
                ])
            };
            let boot = [104, 224, 36, 24];
            Scene {
                windows: one("7-Zip::FM", vec![row("apppatch", 200), row("Boot", 224), row("Branding", 248)]),
                written: vec![written("apppatch", 106, 205), written("Boot", 106, 229), written("Branding", 106, 253)],
                wants: vec![
                    finds("Boot", (120, 236), boot),
                    finds("Boot", (180, 236), boot),
                    finds("Boot", (420, 238), boot),
                    finds("Boot", (820, 236), boot),
                    Want { exact: true, ..finds("Boot", (180, 236), boot) },
                    Want { at: None, ..finds("Boot", (0, 0), boot) },
                ],
            }
        }
        // As on GitHub: a link is only a part of its cell or its place in a list, and all of them
        // have the same name. Beside the link, a click does nothing.
        "links_in_cells" => {
            let link = |name: &str, place: Place| thing(UIA_HyperlinkControlTypeId, name, place, vec![text(name, place)]);
            let row = |name: &str, said: &str, top: i32| {
                thing(UIA_DataItemControlTypeId, "", [20, top, 940, 40], vec![
                    thing(UIA_DataItemControlTypeId, name, [20, top, 400, 40], vec![link(name, [60, top + 8, 8 * name.len() as i32, 24])]),
                    thing(UIA_DataItemControlTypeId, said, [420, top, 540, 40], vec![link(said, [430, top + 8, 8 * said.len() as i32, 24])]),
                ])
            };
            let things = vec![
                thing(UIA_ListItemControlTypeId, "rust-lang", [20, 100, 160, 40], vec![link("rust-lang", [30, 108, 72, 24])]),
                // A link with only a picture in it.
                thing(UIA_ListItemControlTypeId, "Avatar", [300, 100, 160, 40], vec![thing(UIA_HyperlinkControlTypeId, "Avatar", [310, 104, 32, 32], vec![])]),
                row("compiler", "Add myself to the list", 200),
                row("library", "Update the license", 240),
            ];
            let (compiler, said) = ([60, 208, 64, 24], [430, 208, 176, 24]);
            Scene {
                windows: one(BROWSER, vec![page(things)]),
                written: vec![written("compiler", 60, 213), written("Add myself to the list", 430, 213), written("library", 60, 253)],
                wants: vec![
                    finds("compiler", (92, 220), compiler),
                    finds("compiler", (160, 226), compiler),
                    finds("compiler", (380, 226), compiler),
                    finds("compiler", (30, 214), compiler),
                    finds("Add myself to the list", (640, 230), said),
                    finds("rust-lang", (140, 120), [30, 108, 72, 24]),
                    finds("Avatar", (400, 122), [310, 104, 32, 32]),
                    Want { exact: true, ..finds("compiler", (92, 220), compiler) },
                ],
            }
        }
        // A table where the boxes have no names. What someone says stands in the next column.
        "boxes_in_rows" => {
            let row = |name: &str, top: i32| {
                let cell = |name: &str, left: i32, width: i32, inside: Vec<Thing>| thing(UIA_DataItemControlTypeId, name, [left, top, width, 50], inside);
                thing(UIA_DataItemControlTypeId, "", [40, top, 900, 50], vec![
                    cell("", 40, 40, vec![thing(UIA_CheckBoxControlTypeId, "", [54, top + 18, 14, 14], vec![])]),
                    cell(name, 80, 260, vec![text(name, [92, top + 15, 80, 20])]),
                    cell("Lund", 340, 200, vec![text("Lund", [352, top + 15, 40, 20])]),
                    cell("Redigera", 700, 200, vec![button("Redigera", [712, top + 9, 90, 32])]),
                ])
            };
            let (karin, name) = ([54, 268, 14, 14], [80, 250, 260, 50]);
            Scene {
                windows: one(BROWSER, vec![page(vec![row("Anna Lind", 200), row("Karin Ek", 250), row("Omar Haddad", 300)])]),
                written: vec![written("Anna Lind", 92, 218), written("Karin Ek", 92, 268), written("Omar Haddad", 92, 318)],
                wants: vec![
                    finds("Karin Ek", (61, 275), karin),
                    closely(finds("Karin Ek", (61, 275), karin)),
                    finds("checkbox Karin Ek", (61, 275), karin),
                    finds("checkbox", (61, 275), karin),
                    finds("kryssrutan", (61, 275), karin),
                    // One row off, and a little beside the box.
                    never_beside("Karin Ek", (61, 325), karin),
                    finds("checkbox Karin Ek", (130, 275), karin),
                    never_beside("Karin Ek", (74, 278), karin),
                    never_beside("Karin Ek", (46, 270), karin),
                    closely(finds("Karin Ek", (74, 278), karin)),
                    // Someone who points at the name means that.
                    finds("Karin Ek", (130, 275), name),
                    closely(finds("Karin Ek", (130, 275), name)),
                ],
            }
        }
        // Files with two buttons on each row that only have a picture, and no name at all. Above them are some
        // more. In an enlarged picture of the buttons, nobody sees what the rows are called.
        "pictures_on_rows" | "pictures_on_flat_rows" => {
            let files = ["Budget 2026", "Budget 2027", "Semesterlista", "Protokoll"];
            let (star, bin) = (|row: i32| [736, 199 + 55 * row, 40, 40], |row: i32| [782, 199 + 55 * row, 40, 40]);
            let row = |(i, file): (usize, &&str)| {
                let i = i as i32;
                let inside = vec![text(file, [36, 209 + 55 * i, 90, 20]), button("", star(i)), button("", bin(i))];
                if name == "pictures_on_rows" { vec![thing(UIA_DataItemControlTypeId, "", [24, 192 + 55 * i, 900, 55], inside)] } else { inside }
            };
            let above = (0..6).map(|i| button("", [24 + 46 * i, 130, 40, 40]));
            let things = [text("Filer", [24, 84, 60, 30])].into_iter().chain(above).chain(files.iter().enumerate().flat_map(row));
            Scene {
                windows: one(BROWSER, vec![page(things.collect())]),
                written: files.iter().enumerate().map(|(i, file)| written(file, 36, 211 + 55 * i as i32)).collect(),
                wants: vec![
                    finds_beside("papperskorg", "Budget 2027", (801, 272), bin(1)),
                    finds_beside("papperskorg icon", "Budget 2027", (806, 268), bin(1)),
                    finds_beside("stjärnan", "Semesterlista", (757, 330), star(2)),
                    finds_beside("den lilla lådan", "Protokoll", (801, 384), bin(3)),
                    finds("papperskorg Budget 2027", (801, 272), bin(1)),
                    closely(finds_beside("papperskorg", "Budget 2027", (801, 272), bin(1))),
                    // A row off. Then it gets to look once more, also after a closer look.
                    never_beside_that("papperskorg", "Budget 2027", (801, 217), bin(1)),
                    closely(never_beside_that("papperskorg", "Budget 2027", (801, 217), bin(1))),
                    closely(never_beside_that("papperskorg icon", "Budget 2027", (802, 214), bin(1))),
                    closely(never_beside_that("stjärnan", "Budget 2026", (757, 272), star(0))),
                    never_beside_that("papperskorg Budget 2027", "", (801, 217), bin(1)),
                    // It may be the one beside it that is meant.
                    never_beside_that("papperskorg", "Budget 2027", (784, 272), bin(1)),
                    // Those above them.
                    never_beside_that("papperskorg", "", (136, 150), [116, 130, 40, 40]),
                    closely(finds("papperskorg", (136, 150), [116, 130, 40, 40])),
                    never_beside_that("papperskorg", "Filer", (136, 150), [116, 130, 40, 40]),
                    closely(finds_beside("papperskorg", "Filer", (136, 150), [116, 130, 40, 40])),
                ],
            }
        }
        // A table that says nothing about buttons: there are only images on its rows, or not even that. The row of the
        // day above them has none.
        "images_in_cells" | "nothing_in_cells" => {
            let row = |(i, file): (usize, &&str)| {
                let top = 192 + 55 * i as i32;
                let cell = |name: &str, left: i32, width: i32, inside: Vec<Thing>| thing(UIA_DataItemControlTypeId, name, [left, top, width, 55], inside);
                let image = |left: i32| thing(UIA_ImageControlTypeId, "", [left, top + 7, 40, 40], vec![]);
                let images = if name == "images_in_cells" { vec![image(736), image(782)] } else { vec![] };
                let name = cell(file, 24, 600, vec![text(file, [36, top + 17, 90, 20])]);
                thing(UIA_DataItemControlTypeId, file, [24, top, 900, 55], if i == 0 { vec![name] } else { vec![name, cell("", 624, 300, images)] })
            };
            let bin = |row: i32| [782, 199 + 55 * row, 40, 40];
            Scene {
                windows: one(BROWSER, vec![page(["Idag", "Budget 2026", "Budget 2027", "Semesterlista"].iter().enumerate().map(row).collect())]),
                written: vec![],
                wants: vec![
                    // A row off, in a closer look and before that.
                    closely(never_beside_that("papperskorg", "Budget 2027", (801, 272), bin(2))),
                    closely(never_beside_that("papperskorg", "Budget 2026", (801, 382), bin(1))),
                    never_beside_that("papperskorg", "Budget 2027", (801, 272), bin(2)),
                    // Right at it.
                    closely(finds_beside("papperskorg", "Budget 2027", (801, 327), bin(2))),
                    // The name of the day is for all below it.
                    closely(finds_beside("papperskorg", "Idag", (801, 272), bin(1))),
                    closely(finds("papperskorg", (801, 272), bin(1))),
                ],
            }
        }
        // Who works when. The days stand above the columns, and one name is for three rows. Two people have the same name.
        "a_week_of_images" | "a_week_of_buttons" => {
            let buttons = name == "a_week_of_buttons";
            let cell = |name: &str, [left, top, width, height]: Place, inside: Vec<Thing>| thing(UIA_DataItemControlTypeId, name, [left, top, width, height], inside);
            let word = |words: &str, [left, top, _, height]: Place| text(words, [left + 12, top + height / 2 - 10, 80, 20]);
            let named = |name: &str, place: Place| cell(name, place, vec![word(name, place)]);
            let days = |top: i32| (0..3).map(move |day| [224 + 200 * day, top, 200, 50]);
            let titles = ["Måndag", "Tisdag", "Onsdag"].iter().zip(days(100)).map(|(day, place)| named(day, place));
            let row = |top: i32, first: Vec<Thing>| thing(UIA_DataItemControlTypeId, "", [24, top, 800, 50], first.into_iter().chain(days(top).map(|place| cell("", place, if buttons { vec![button("", [place[0] + 80, top + 5, 40, 40])] } else { vec![] }))).collect());
            let head = thing(UIA_DataItemControlTypeId, "", [24, 100, 800, 50], [cell("", [24, 100, 200, 50], vec![])].into_iter().chain(titles).collect());
            // This one is as high as three rows.
            let karin = named("Karin Ek", [24, 150, 200, 150]);
            let rows = vec![
                head, row(150, vec![karin]), row(200, vec![]), row(250, vec![]),
                row(300, vec![named("Bo Strand", [24, 300, 200, 50])]), row(350, vec![named("Anna Lind", [24, 350, 200, 50])]), row(400, vec![named("Bo Strand", [24, 400, 200, 50])]),
                row(450, vec![named("Omar Haddad", [24, 450, 200, 50])]),
            ];
            let at = |day: i32, top: i32| if buttons { [304 + 200 * day, top + 5, 40, 40] } else { [224 + 200 * day, top, 200, 50] };
            Scene {
                windows: one(BROWSER, vec![page(rows)]),
                written: vec![],
                wants: vec![
                    // The day is above the column that it points at, and the name is for the row.
                    closely(finds_beside("solen", "Tisdag", (520, 475), at(1, 450))),
                    closely(finds_beside("solen", "Karin Ek", (520, 175), at(1, 150))),
                    closely(finds_beside("solen", "Karin Ek", (520, 275), at(1, 250))),
                    // Nobody knows which one of them it means, a row off from both.
                    closely(finds_beside("solen", "Bo Strand", (520, 375), at(1, 350))),
                    closely(never_beside_that("solen", "Bo Strand", (520, 475), at(1, 400))),
                    closely(never_beside_that("solen", "Anna Lind", (720, 420), at(2, 350))),
                ],
            }
        }
        // The same in an app that draws everything by itself.
        "drawn_rows" => Scene {
            windows: one(BROWSER, vec![page(vec![])]),
            written: ["Budget 2026", "Budget 2027", "Semesterlista", "Protokoll"].iter().enumerate().flat_map(|(i, file)| {
                let top = 211 + 55 * i as i32;
                [written(file, 36, top), written(NOBODY_READS, 750, top), written(NOBODY_READS, 796, top)]
            }).collect(),
            wants: vec![never_beside_that("papperskorg", "Budget 2027", (801, 272), NOWHERE)],
        },
        // The same on cards, where the name stands below.
        "pictures_on_cards" => {
            let (heart, share) = (|across: i32, down: i32| [220 + 240 * across, 92 + 204 * down, 32, 32], |across: i32, down: i32| [180 + 240 * across, 92 + 204 * down, 32, 32]);
            let names = ["Stuga i Åre", "Villa i Lund", "Rum i Umeå", "Torp i Falun", "Loft i Malmö", "Gård i Visby"];
            let card = |(i, name): (usize, &&str)| {
                let (across, down) = (i as i32 % 3, i as i32 / 3);
                let (left, top) = (40 + 240 * across, 84 + 204 * down);
                let inside = vec![button("", share(across, down)), button("", heart(across, down)), text(name, [left, top + 160, 120, 20]), text("12 500 kr", [left, top + 182, 80, 16])];
                thing(UIA_ListItemControlTypeId, "", [left, top, 220, 200], inside)
            };
            Scene {
                windows: one(BROWSER, vec![page(names.iter().enumerate().map(card).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("hjärtat", "Loft i Malmö", (476, 312), heart(1, 1)),
                    closely(finds_beside("hjärtat", "Loft i Malmö", (478, 310), heart(1, 1))),
                    // Right at the card above it, and at the one beside it.
                    never_beside_that("hjärtat", "Loft i Malmö", (476, 108), heart(1, 1)),
                    never_beside_that("hjärtat", "Loft i Malmö", (236, 312), heart(1, 1)),
                ],
            }
        }
        // The same buttons on every row, and the AI tells which row it means. It often points
        // at the row above or below.
        "customers" => {
            let row = |name: &str, top: i32| {
                let cell = |name: &str, left: i32, width: i32, inside: Vec<Thing>| thing(UIA_DataItemControlTypeId, name, [left, top, width, 28], inside);
                thing(UIA_DataItemControlTypeId, "", [20, top, 900, 28], vec![
                    cell("", 20, 40, vec![thing(UIA_CheckBoxControlTypeId, "", [34, top + 7, 14, 14], vec![])]),
                    cell(name, 60, 260, vec![text(name, [72, top + 5, 90, 18])]),
                    cell("", 600, 320, vec![
                        button("Redigera", [610, top + 2, 80, 24]),
                        button("Ta bort", [700, top + 2, 70, 24]),
                        thing(UIA_CheckBoxControlTypeId, "", [800, top + 7, 14, 14], vec![]),
                    ]),
                ])
            };
            // She is the one who is logged in, too.
            let mut things = vec![thing(UIA_HyperlinkControlTypeId, "Karin Ek", [820, 90, 60, 20], vec![]), button("Redigera", [890, 88, 80, 24])];
            things.extend(["Anna Lind", "Karin Ek", "Karin Ekström", "Omar Haddad"].iter().enumerate().map(|(i, name)| row(name, 200 + 28 * i as i32)));
            let (edit, delete, tick) = (|n: i32| [610, 202 + 28 * n, 80, 24], |n: i32| [700, 202 + 28 * n, 70, 24], |n: i32| [34, 207 + 28 * n, 14, 14]);
            Scene {
                windows: one(BROWSER, vec![page(things)]),
                written: vec![],
                wants: vec![
                    finds_beside("Redigera", "Karin Ek", (650, 242), edit(1)),
                    // One row off, both ways, and too far to the side.
                    finds_beside("Redigera", "Karin Ek", (650, 216), edit(1)),
                    finds_beside("Redigera", "Karin Ek", (650, 270), edit(1)),
                    finds_beside("Redigera", "Karin Ek", (800, 246), edit(1)),
                    finds_beside("Redigera", "Karin Ekström", (650, 242), edit(2)),
                    finds_beside("Ta bort", "Omar Haddad", (735, 270), delete(3)),
                    finds_beside("trash can", "Anna Lind", (735, 236), delete(0)),
                    finds_beside("trash can", "Karin Ek", (560, 242), delete(1)),
                    // Beside another box, and right on it.
                    finds_beside("Ta bort", "Karin Ek", (788, 242), delete(1)),
                    finds_beside("Ta bort", "Karin Ek", (806, 242), delete(1)),
                    finds_beside("checkbox", "Omar Haddad", (41, 270), tick(3)),
                    finds_beside("checkbox", "Karin Ek", (80, 242), tick(1)),
                    // An AI may well say all of it at once.
                    finds("Redigera Karin Ek", (650, 270), edit(1)),
                    finds("Redigera (Omar Haddad)", (650, 270), edit(3)),
                    finds("Ta bort för Anna Lind", (740, 220), delete(0)),
                    finds("papperskorgen Anna Lind", (740, 220), delete(0)),
                    // Without a place, only the words say which one it is.
                    Want { at: None, ..finds_beside("Redigera", "Omar Haddad", (0, 0), edit(3)) },
                    Want { at: None, ..never_beside("Redigera", (0, 0), NOWHERE) },
                    Want { at: None, at_once: false, ..finds_beside("Redigera", "Kundlista", (0, 0), NOWHERE) },
                    // Nobody there is called that, so nothing says which one it is.
                    never_beside("Redigera Sven Ås", (650, 242), NOWHERE),
                    // It's right at one, and the words beside it are nowhere.
                    finds_beside("Redigera", "Kundlista", (650, 242), edit(1)),
                    // After a closer look, too, the name says more than the place.
                    Want { exact: true, ..finds_beside("Redigera", "Karin Ek", (650, 270), edit(1)) },
                    Want { exact: true, ..finds_beside("Redigera", "Kundlista", (650, 270), edit(2)) },
                    // Only a part of the name, and right at the button of somebody else.
                    Want { at_once: false, ..finds_beside("Redigera", "Haddad", (650, 242), NOWHERE) },
                    finds_beside("Redigera", "Haddad", (720, 296), edit(3)),
                    Want { exact: true, ..finds("Redigera Karin Ek", (650, 242), edit(1)) },
                ],
            }
        }
        // High rows, where a cell is called what the buttons in it say. An AI that sees the
        // screen badly points several rows wrong, but it can still read the names.
        "high_rows" => {
            let row = |name: &str, top: i32| {
                let cell = |name: &str, left: i32, width: i32, inside: Vec<Thing>| thing(UIA_DataItemControlTypeId, name, [left, top, width, 50], inside);
                thing(UIA_DataItemControlTypeId, "", [20, top, 940, 50], vec![
                    cell(name, 20, 300, vec![text(name, [32, top + 16, 90, 18])]),
                    cell("Redigera Ta bort", 330, 630, vec![button("Redigera", [340, top + 8, 80, 34]), button("Ta bort", [430, top + 8, 70, 34])]),
                ])
            };
            let names = ["Anna Lind", "Bo Strand", "Cecilia Falk", "Karin Ek", "Lars Nyman", "Omar Haddad", "Petra Sund", "Sven Ås", "Karin Ekström", "Tove Berg"];
            let (edit, delete) = (|n: i32| [340, 158 + 50 * n, 80, 34], |n: i32| [430, 158 + 50 * n, 70, 34]);
            Scene {
                windows: one(BROWSER, vec![page(names.iter().enumerate().map(|(i, name)| row(name, 150 + 50 * i as i32)).collect())]),
                written: vec![],
                wants: vec![
                    // This is how wrong a real one was: three rows, and far to the side.
                    finds_beside("Redigera", "Karin Ek", (641, 192), edit(3)),
                    finds_beside("Ta bort", "Karin Ek", (560, 430), delete(3)),
                    // Right at the button of somebody else.
                    finds_beside("Redigera", "Karin Ek", (380, 275), edit(3)),
                    // Further away than that, it gets to look closer, and there.
                    Want { at_once: false, ..finds_beside("Redigera", "Karin Ek", (380, 575), edit(3)) },
                    Want { at_once: false, ..finds_beside("Ta bort", "Petra Sund", (640, 40), delete(6)) },
                    Want { at_once: false, ..finds_beside("Redigera", "Karin Ek", (880, 325), edit(3)) },
                    // The same when it has looked closer in the wrong place.
                    Want { exact: true, at_once: false, ..finds_beside("Redigera", "Karin Ek", (641, 192), edit(3)) },
                    Want { exact: true, at_once: false, ..finds_beside("Redigera", "Karin Ek", (380, 225), edit(3)) },
                    // And then it's as far up or down as one row.
                    Want { exact: true, ..finds_beside("Redigera", "Karin Ek", (400, 325), edit(3)) },
                    Want { exact: true, ..finds_beside("Redigera", "Karin Ek", (460, 300), edit(3)) },
                    // Nobody is called that. It could be anyone who isn't pointed right at.
                    Want { at_once: false, ..finds_beside("Ta bort", "Petra Lund", (640, 40), NOWHERE) },
                    Want { at_once: false, ..finds_beside("Ta bort", "Kundlista", (640, 40), NOWHERE) },
                    Want { at_once: false, ..finds_beside("Ta bort", "Kundlista", (640, 225), NOWHERE) },
                    finds_beside("Ta bort", "Kundlista", (460, 225), delete(1)),
                    Want { exact: true, ..finds_beside("Redigera", "Kundlista", (380, 225), edit(1)) },
                    // Only a name that is written just like that says more than the place then.
                    Want { exact: true, ..finds_beside("Redigera", "Ekström", (380, 325), edit(3)) },
                ],
            }
        }
        // Several boxes on every row, one for each day.
        "days" => {
            let row = |name: &str, top: i32| {
                let mut inside = vec![text(name, [40, top + 6, 90, 18])];
                inside.extend((0..5).map(|day| thing(UIA_CheckBoxControlTypeId, "", [300 + 100 * day, top + 7, 16, 16], vec![])));
                thing(UIA_GroupControlTypeId, "", [20, top, 800, 30], inside)
            };
            let tick = |row: i32, day: i32| [300 + 100 * day, 207 + 30 * row, 16, 16];
            Scene {
                windows: one(BROWSER, vec![page(vec![row("Anna", 200), row("Karin", 230), row("Omar", 260)])]),
                written: vec![],
                wants: vec![
                    finds_beside("checkbox", "Karin", (508, 246), tick(1, 2)),
                    finds_beside("checkbox", "Karin", (508, 215), tick(1, 2)),
                    finds("checkbox Karin", (522, 270), tick(1, 2)),
                    // Between two of them.
                    Want { at_once: false, ..finds_beside("checkbox", "Karin", (558, 246), tick(1, 2)) },
                ],
            }
        }
        // The same words on every card in a row, with the AI too far to the side. On many pages
        // they are only text, and nothing says that they can be clicked.
        "cards" | "cards_in_words" => {
            let read_more = |place: Place| match name {
                "cards" => thing(UIA_HyperlinkControlTypeId, "Läs mer", place, vec![text("Läs mer", place)]),
                _ => text("Läs mer", place),
            };
            let card = |city: &str, left: i32| [
                text(&format!("Nytt från {city}"), [left, 200, 140, 24]),
                text(&format!("Lagret i {city} byggs ut."), [left, 236, 200, 18]),
                read_more([left, 280, 60, 20]),
            ];
            let (umea, lulea) = ([340, 280, 60, 20], [620, 280, 60, 20]);
            let read = |left: i32| written("Läs mer", left, 283);
            Scene {
                windows: one(BROWSER, vec![page([card("Kiruna", 60), card("Umeå", 340), card("Luleå", 620)].concat())]),
                written: vec![read(60), read(340), read(620)],
                wants: vec![
                    finds("Läs mer", (370, 290), umea),
                    finds("Läs mer", (430, 294), umea),
                    finds("Läs mer", (320, 286), umea),
                    // Nearer to another one than to the one that is meant.
                    never_beside("Läs mer", (560, 290), umea),
                    never_beside("Läs mer", (180, 290), umea),
                    never_beside("Läs mer", (470, 290), lulea),
                    finds_beside("Läs mer", "Umeå", (560, 290), umea),
                    finds_beside("Läs mer", "Umeå", (180, 290), umea),
                    finds_beside("Läs mer", "Nytt från Luleå", (470, 290), lulea),
                    finds("Läs mer om Luleå", (470, 290), lulea),
                    finds("Läs mer (Nytt från Umeå)", (380, 290), umea),
                    // It points right at another one than it says.
                    never_beside("Läs mer om Luleå", (370, 290), lulea),
                    Want { exact: true, ..finds("Läs mer", (430, 294), umea) },
                ],
            }
        }
        // Two rows of cards. An AI may name one in the upper row and point in the lower.
        "rows_of_cards" | "rows_of_cards_in_boxes" => {
            let in_boxes = name == "rows_of_cards_in_boxes";
            let card = |city: &str, left: i32, top: i32| {
                let inside = vec![
                    text(&format!("Nytt från {city}"), [left, top, 140, 24]),
                    text(&format!("Lagret i {city} byggs ut."), [left, top + 36, 200, 18]),
                    thing(UIA_HyperlinkControlTypeId, "Läs mer", [left, top + 80, 60, 20], vec![]),
                ];
                if in_boxes { vec![thing(UIA_ListItemControlTypeId, "", [left - 10, top - 10, 260, 130], inside)] } else { inside }
            };
            let (upper, lower) = (|left: i32| [left, 180, 60, 20], |left: i32| [left, 400, 60, 20]);
            let cards = [card("Kiruna", 60, 100), card("Umeå", 340, 100), card("Luleå", 620, 100), card("Gävle", 60, 320), card("Lund", 340, 320), card("Malmö", 620, 320)];
            Scene {
                windows: one(BROWSER, vec![page([cards.concat(), vec![button("Alla nyheter", [620, 480, 100, 24])]].concat())]),
                written: vec![],
                wants: vec![
                    finds_beside("Läs mer", "Kiruna", (90, 190), upper(60)),
                    finds_beside("Läs mer", "Lund", (400, 396), lower(340)),
                    finds_beside("Läs mer", "Nytt från Malmö", (560, 420), lower(620)),
                    // Right at the one below or above, and between them.
                    Want { at_once: false, ..finds_beside("Läs mer", "Kiruna", (90, 410), upper(60)) },
                    Want { at_once: false, ..finds_beside("Läs mer", "Kiruna", (180, 380), upper(60)) },
                    Want { at_once: false, ..finds_beside("Läs mer", "Lund", (370, 190), lower(340)) },
                    Want { at_once: false, ..finds_beside("Läs mer", "Luleå", (650, 620), upper(620)) },
                    Want { at_once: false, ..finds_beside("Läs mer", "Nytt från Kiruna", (90, 410), upper(60)) },
                    Want { at_once: in_boxes, ..finds_beside("Läs mer", "Nytt från Lund", (90, 410), lower(340)) },
                    Want { exact: true, at_once: false, ..finds_beside("Läs mer", "Nytt från Lund", (370, 190), if in_boxes { lower(340) } else { upper(340) }) },
                    // There is only one of this, so what stands beside it doesn't matter.
                    finds_beside("Alla nyheter", "Nytt från Malmö", (720, 560), [620, 480, 100, 24]),
                ],
            }
        }
        // Settings on a page. A section is called what its link in the menu to the left is, and
        // that link is level with the button of another section.
        "menu_and_sections" | "menu_and_sections_far" | "long_menu" | "sections_in_boxes" => {
            let step = if name == "menu_and_sections_far" { 260 } else { 130 };
            let link = |(i, name): (usize, &&str)| {
                let top = 110 + 42 * i as i32;
                thing(UIA_HyperlinkControlTypeId, name, [20, top, 180, 36], vec![text(name, [32, top + 8, 100, 20])])
            };
            let in_boxes = name == "sections_in_boxes";
            let section = |name: &str, top: i32| {
                let inside = vec![text(name, [260, top, 160, 24]), text("Senast ändrat i maj", [260, top + 28, 200, 18]), button("Redigera", [600, top + 56, 90, 32])];
                if in_boxes { vec![thing(UIA_GroupControlTypeId, "", [250, top - 8, 700, 110], inside)] } else { inside }
            };
            let links = ["Profil", "Lösenord", "Betalning", "Aviseringar", "Språk", "Integritet", "Enheter", "Faktura"];
            let menu = links.iter().take(if name.starts_with("menu") { 3 } else { 8 }).enumerate().map(link).collect();
            let (at, edit) = ((645, 172 + step), [600, 156 + step, 90, 32]);
            Scene {
                windows: one(BROWSER, vec![page([menu, section("Profil", 100), section("Lösenord", 100 + step)].concat())]),
                written: vec![],
                wants: vec![
                    Want { at_once: in_boxes, ..finds_beside("Redigera", "Lösenord", at, edit) },
                    Want { at_once: in_boxes, ..finds_beside("Redigera", "Lösenord", (at.0 + 60, at.1 + 4), edit) },
                    Want { exact: true, ..finds_beside("Redigera", "Lösenord", at, edit) },
                ],
            }
        }
        // Cards of different heights in two columns. The heading of one is level with the link on
        // the other.
        "two_columns" => {
            let card = |name: &str, left: i32, top: i32| [text(name, [left, top, 160, 24]), thing(UIA_HyperlinkControlTypeId, "Läs mer", [left, top + 150, 60, 20], vec![])];
            Scene {
                windows: one(BROWSER, vec![page([card("Snö i norr", 60, 250), card("Fler tåg", 500, 100)].concat())]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Läs mer", "Snö i norr", (90, 410), [60, 400, 60, 20]) },
                    Want { exact: true, ..finds_beside("Läs mer", "Snö i norr", (90, 410), [60, 400, 60, 20]) },
                ],
            }
        }
        // One customer for three rows. The name is in the middle of a cell that is as high as all
        // of them, and in a table that cell belongs to the first one.
        "merged_cells" | "merged_in_a_table" => {
            let edit = |n: i32| [610, 206 + 40 * n, 80, 28];
            let in_a_table = name == "merged_in_a_table";
            let name_of = |name: &str, first: i32, rows: i32| {
                let place = [30, 200 + 40 * first, 140, 40 * rows];
                let words = text(name, [40, place[1] + 20 * rows - 10, 80, 20]);
                if in_a_table { thing(UIA_DataItemControlTypeId, name, place, vec![words]) } else { words }
            };
            let row = |n: i32, first: Vec<Thing>| {
                let things = [vec![text(["Skor", "Byxor", "Jacka", "Mössa", "Halsduk"][n as usize], [200, 210 + 40 * n, 60, 20]), button("Redigera", edit(n))], first].concat();
                if in_a_table { vec![thing(UIA_DataItemControlTypeId, "", [20, 200 + 40 * n, 900, 40], things)] } else { things }
            };
            let rows = [
                row(0, vec![name_of("Bo Strand", 0, 1)]), row(1, vec![name_of("Karin Ek", 1, 3)]), row(2, vec![]), row(3, vec![]), row(4, vec![name_of("Omar Haddad", 4, 1)]),
            ];
            Scene {
                windows: one(BROWSER, vec![page(rows.concat())]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Redigera", "Karin Ek", (650, 340), edit(3)) },
                    Want { exact: true, ..finds_beside("Redigera", "Karin Ek", (650, 340), edit(3)) },
                    Want { exact: true, ..finds_beside("Redigera", "Karin Ek", (650, 260), edit(1)) },
                    // His own name is on this one.
                    Want { at_once: false, ..finds_beside("Redigera", "Bo Strand", (650, 380), edit(0)) },
                    finds_beside("Redigera", "Omar Haddad", (650, 380), edit(4)),
                ],
            }
        }
        // A folder with new mail in it, and the heading of the list, which is only its name.
        "folder_and_heading" | "folder_in_a_tree" => {
            let in_a_tree = name == "folder_in_a_tree";
            let folder = |name: &str, top: i32| {
                let (it, more) = (|inside| thing(UIA_TreeItemControlTypeId, name, [20, top, 200, 30], inside), button("Fler alternativ", [190, top + 3, 24, 24]));
                if in_a_tree { vec![it(vec![more])] } else { vec![it(vec![]), more] }
            };
            let heading = vec![text("Inkorg", [260, 100, 80, 28]), button("Fler alternativ", [900, 100, 28, 28]), text("Hej, här kommer listan", [260, 234, 300, 20])];
            Scene {
                windows: one(BROWSER, vec![page([folder("Alla konton", 100), folder("Favoriter", 200), folder("Inkorg (3)", 230), folder("Utkast", 260), heading].concat())]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Fler alternativ", "Inkorg", (202, 245), [190, 233, 24, 24]) },
                    Want { exact: true, ..finds_beside("Fler alternativ", "Inkorg", (202, 245), [190, 233, 24, 24]) },
                    finds_beside("Fler alternativ", "Inkorg", (912, 112), [900, 100, 28, 28]),
                    // Pointing at the folder below.
                    Want { at_once: false, ..finds_beside("Fler alternativ", "Inkorg (3)", (202, 275), [190, 233, 24, 24]) },
                ],
            }
        }
        // As in many shops: a heart on each picture, and the name below the picture. The heart of
        // the card below is nearer to the name.
        "hearts" | "hearts_in_cards" | "hearts_on_links" => {
            // Where the card is a link, a browser gives it all the words and tells of nothing in it.
            let (in_cards, links) = (name != "hearts", name == "hearts_on_links");
            let card = |name: &str, left: i32, top: i32| {
                if links {
                    let link = thing(UIA_HyperlinkControlTypeId, &format!("{name} 12 500 kr"), [left, top, 220, 200], vec![]);
                    return vec![link, button("Spara", [left + 180, top + 8, 32, 32])];
                }
                let inside = vec![button("Spara", [left + 180, top + 8, 32, 32]), text(name, [left, top + 160, 120, 20]), text("12 500 kr", [left, top + 182, 80, 16])];
                if in_cards { vec![thing(UIA_ListItemControlTypeId, "", [left, top, 220, 200], inside)] } else { inside }
            };
            let names = ["Stuga i Åre", "Villa i Lund", "Rum i Umeå", "Torp i Falun", "Loft i Malmö", "Gård i Visby", "Båt i Kalix", "Hus i Ystad", "Lada i Skara"];
            let cards: Vec<Thing> = names.iter().enumerate().flat_map(|(i, name)| card(name, 40 + 240 * (i as i32 % 3), 84 + 204 * (i as i32 / 3))).collect();
            let heart = |across: i32, down: i32| [220 + 240 * across, 92 + 204 * down, 32, 32];
            Scene {
                windows: one(BROWSER, vec![page(cards)]),
                written: vec![],
                wants: vec![
                    Want { at_once: in_cards, ..finds_beside("Spara", "Villa i Lund", (476, 108), heart(1, 0)) },
                    Want { at_once: in_cards, ..finds_beside("Spara", "Loft i Malmö", (476, 312), heart(1, 1)) },
                    Want { at_once: in_cards, ..finds_beside("Spara", "Hus i Ystad", (476, 516), heart(1, 2)) },
                    // Just beside it.
                    Want { at_once: in_cards, ..finds_beside("Spara", "Loft i Malmö", (444, 318), heart(1, 1)) },
                    Want { exact: true, ..finds_beside("Spara", "Loft i Malmö", (476, 312), heart(1, 1)) },
                    // Further from it, and nearer to the one before.
                    Want { at_once: in_cards, ..finds_beside("Spara", "Loft i Malmö", (340, 350), if in_cards { heart(1, 1) } else { NOWHERE }) },
                    // Right at another one.
                    Want { at_once: false, ..finds_beside("Spara", "Loft i Malmö", (236, 312), if in_cards { heart(1, 1) } else { NOWHERE }) },
                ],
            }
        }
        // Three dots after each name in a row. Those of the video before are nearer to the name.
        "videos" => {
            let video = |name: &str, left: i32| [text(name, [left, 304, 90, 20]), button("Fler åtgärder", [left + 270, 300, 28, 30])];
            Scene {
                windows: one(BROWSER, vec![page([video("Laga en cykel", 20), video("Odla tomater", 330), video("Baka surdeg", 640)].concat())]),
                written: vec![],
                wants: vec![
                    finds_beside("three dots", "Odla tomater", (614, 315), [600, 300, 28, 30]),
                    // Just beside it, and below.
                    finds_beside("three dots", "Odla tomater", (584, 306), [600, 300, 28, 30]),
                    finds_beside("three dots", "Odla tomater", (614, 370), [600, 300, 28, 30]),
                    Want { at_once: false, ..finds_beside("three dots", "Odla tomater", (450, 315), NOWHERE) },
                ],
            }
        }
        // A button for each day and time. The words tell the time, and the place which day it is.
        "week" | "week_in_a_table" => {
            let in_a_table = name == "week_in_a_table";
            let row = |(i, time): (usize, &&str)| {
                let top = 200 + 44 * i as i32;
                let (time, book) = (text(time, [40, top + 6, 40, 18]), |day: i32| button("Boka", [140 + 150 * day, top, 80, 30]));
                if !in_a_table {
                    return (0..5).map(book).chain([time]).collect::<Vec<Thing>>();
                }
                // Each cell is called what the button in it is.
                // They lie a pixel over each other, as when Windows enlarges everything by 125%.
                let cell = |day: i32| thing(UIA_DataItemControlTypeId, "Boka", [130 + 150 * day, top - 7, 151, 45], vec![book(day)]);
                let head = thing(UIA_DataItemControlTypeId, &time.name.clone(), [30, top - 7, 100, 44], vec![time]);
                vec![thing(UIA_DataItemControlTypeId, "", [30, top - 7, 850, 44], [head].into_iter().chain((0..5).map(cell)).collect())]
            };
            let book = |day: i32, row: i32| [140 + 150 * day, 200 + 44 * row, 80, 30];
            let day = |(i, name): (usize, &&str)| {
                let left = 130 + 150 * i as i32;
                let name = text(name, [left + 10, 164, 60, 20]);
                if in_a_table { thing(UIA_DataItemControlTypeId, &name.name.clone(), [left, 155, 151, 39], vec![name]) } else { name }
            };
            let days: Vec<Thing> = ["Måndag", "Tisdag", "Onsdag", "Torsdag", "Fredag"].iter().enumerate().map(day).collect();
            let days = if in_a_table { vec![thing(UIA_DataItemControlTypeId, "", [30, 155, 850, 39], days)] } else { days };
            Scene {
                windows: one(BROWSER, vec![page(days.into_iter().chain(["08:00", "10:00", "13:00", "15:00"].iter().enumerate().flat_map(row)).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("Boka", "13:00", (330, 303), book(1, 2)),
                    // One row off, both ways.
                    finds_beside("Boka", "13:00", (330, 259), book(1, 2)),
                    finds_beside("Boka", "10:00", (630, 303), book(3, 1)),
                    // Between two days. In a table, the cell tells.
                    Want { at_once: false, ..finds_beside("Boka", "10:00", (405, 259), if in_a_table { book(1, 1) } else { NOWHERE }) },
                    // Far beside the last one.
                    Want { at_once: false, ..finds_beside("Boka", "10:00", (960, 259), NOWHERE) },
                    // Just beside a cell on Monday, and that isn't Tuesday.
                    Want { at_once: false, ..finds_beside("Boka", "Tisdag", (126, 303), NOWHERE) },
                    Want { at_once: false, ..finds_beside("Boka", "Tisdag", (330, 303), book(1, 2)) },
                ],
            }
        }
        // The same name in rows that lie close to each other.
        "the_same_customer" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 200 + 24 * i as i32;
                let inside = vec![text(name, [40, top + 3, 90, 18]), button("Redigera", [610, top + 2, 80, 20])];
                thing(UIA_DataItemControlTypeId, "", [20, top, 900, 24], inside)
            };
            let edit = |n: i32| [610, 202 + 24 * n, 80, 20];
            Scene {
                windows: one(BROWSER, vec![page(["Bo Strand", "Karin Ek", "Karin Ek", "Karin Ek", "Omar Haddad"].iter().enumerate().map(row).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("Redigera", "Karin Ek", (650, 260), edit(2)),
                    // Between two of them, and beside the last.
                    Want { at_once: false, ..finds_beside("Redigera", "Karin Ek", (704, 248), NOWHERE) },
                    finds_beside("Redigera", "Karin Ek", (704, 286), edit(3)),
                ],
            }
        }
        // “Redigera” in the part of the page that is about the profile, and another button whose
        // name says both.
        "edit_profile" => {
            let part = |name: &str, top: i32| {
                let inside = vec![text(name, [260, top, 160, 24]), button("Redigera", [600, top + 40, 90, 32])];
                thing(UIA_GroupControlTypeId, "", [250, top - 8, 700, 90], inside)
            };
            Scene {
                windows: one(BROWSER, vec![page(vec![button("Redigera profil", [820, 90, 150, 32]), part("Profil", 200), part("Betalning", 320)])]),
                written: vec![],
                wants: vec![
                    finds_beside("Redigera", "Profil", (645, 256), [600, 240, 90, 32]),
                    finds_beside("Redigera", "Betalning", (645, 256), [600, 360, 90, 32]),
                    finds_beside("Redigera profil", "Profil", (890, 105), [820, 90, 150, 32]),
                    Want { at_once: false, ..finds_beside("Redigera", "Profil", (645, 376), [600, 240, 90, 32]) },
                ],
            }
        }
        // One heading for several rows with the same button.
        "one_heading" | "one_heading_in_a_box" => {
            let row = |name: &str, top: i32| vec![text(name, [60, top + 6, 100, 18]), button("Ändra", [600, top, 80, 30])];
            let part = |heading: &str, top: i32| {
                let inside = [vec![text(heading, [60, top, 200, 28])], row("Namn", top + 50), row("E-post", top + 100), row("Telefon", top + 150)].concat();
                if name == "one_heading" { inside } else { vec![thing(UIA_GroupControlTypeId, "", [40, top - 10, 700, 200], inside)] }
            };
            Scene {
                windows: one(BROWSER, vec![page([part("Kontaktuppgifter", 100), part("Närmast anhörig", 340)].concat())]),
                written: vec![],
                wants: vec![
                    Want { at_once: name != "one_heading", ..finds_beside("Ändra", "Kontaktuppgifter", (640, 265), [600, 250, 80, 30]) },
                    Want { exact: true, ..finds_beside("Ändra", "Kontaktuppgifter", (640, 265), [600, 250, 80, 30]) },
                    finds_beside("Ändra", "Telefon", (640, 265), [600, 250, 80, 30]),
                    // The same words are in both parts, and the AI points at the row below.
                    finds_beside("Ändra", "E-post", (640, 260), [600, 200, 80, 30]),
                    finds_beside("Ändra", "E-post", (640, 500), [600, 440, 80, 30]),
                ],
            }
        }
        // The words can only be read. The page has another button with the first of them, and a
        // heading with the last.
        "only_drawn" => Scene {
            windows: one(BROWSER, vec![page(vec![text("Konto", [40, 100, 60, 24]), button("Ta bort", [700, 150, 80, 30]), text("Roller", [40, 300, 60, 24]), button("Lägg till", [700, 297, 80, 30]), button("", [100, 580, 40, 40])])]),
            written: vec![written("Ta bort konto", 100, 500), written("Lägg till roller", 100, 540)],
            wants: vec![
                finds("Ta bort konto", (150, 507), [100, 500, 130, 14]),
                // The same when they are in a row.
                finds("Lägg till roller", (150, 547), [100, 540, 135, 14]),
                // A picture without a name, right where it points.
                Want { at_once: false, ..finds("Ta bort konto", (120, 600), [100, 580, 40, 40]) },
            ],
        },
        // Pictures with their names in them, and hearts that are called what they are on. One of
        // them is in the menu, too.
        "named_hearts" => {
            let heart = |(i, name): (usize, &&str)| button(&format!("Spara {name}"), [400 + 200 * i as i32, 120, 32, 32]);
            let hearts = ["Stuga i Åre", "Villa i Lund", "Rum i Umeå"].iter().enumerate().map(heart).collect();
            Scene {
                windows: one(BROWSER, vec![page([vec![text("Senast visade", [20, 300, 100, 20]), thing(UIA_HyperlinkControlTypeId, "Villa i Lund", [20, 330, 100, 20], vec![])], hearts].concat())]),
                written: vec![],
                wants: vec![
                    finds_beside("Spara", "Villa i Lund", (616, 136), [600, 120, 32, 32]),
                    finds_beside("heart icon", "Villa i Lund", (640, 140), [600, 120, 32, 32]),
                    // Right at another one.
                    finds_beside("Spara", "Villa i Lund", (416, 136), [600, 120, 32, 32]),
                    finds_beside("heart icon", "Rum i Umeå", (616, 136), [800, 120, 32, 32]),
                ],
            }
        }
        // Each picture of a bin is called what its row is, or has its number, and there is one for
        // all that are chosen.
        "named_bins" | "numbered_bins" => {
            let names = ["Anna Lind", "Bo Strand", "Karin Ek", "Omar Haddad", "Petra Sund", "Vera Holm"];
            let row = |(i, who): (usize, &&str)| {
                let top = 200 + 40 * i as i32;
                // On the last one, nothing but the bin can be seen.
                let who = if name == "numbered_bins" && i == 5 { "" } else { who };
                let bin = if name == "named_bins" { format!("Ta bort {who}") } else { format!("Ta bort {}", 1040 + i) };
                thing(UIA_ListItemControlTypeId, who, [200, top, 700, 40], vec![text(who, [220, top + 10, 120, 20]), button(&bin, [800, top + 5, 30, 30])])
            };
            let bin = |n: i32| [800, 205 + 40 * n, 30, 30];
            Scene {
                windows: one(BROWSER, vec![page([vec![button("Ta bort", [720, 150, 80, 30])], names.iter().enumerate().map(row).collect()].concat())]),
                written: vec![],
                wants: vec![
                    // One row wrong, and two.
                    finds_beside("trash can", "Karin Ek", (815, 340), bin(2)),
                    finds_beside("trash can", "Karin Ek", (815, 380), bin(2)),
                    Want { at_once: false, exact: true, ..finds_beside("trash can", "Karin Ek", (815, 340), bin(2)) },
                    // Just beside the right one.
                    finds_beside("Ta bort", "Bo Strand", (838, 262), bin(1)),
                    finds_beside("Ta bort", "Karin Ek", (815, 300), bin(2)),
                    // And the one for all of them.
                    finds("Ta bort", (760, 165), [720, 150, 80, 30]),
                    // Nobody is called that.
                    Want { at_once: false, ..finds_beside("Ta bort", "Kundlista", (838, 262), bin(1)) },
                    // Right at one that may be hers as well, as far as anyone can see.
                    Want { at_once: false, ..finds_beside("trash can", "Petra Sund", (815, 420), if name == "named_bins" { bin(4) } else { NOWHERE }) },
                ],
            }
        }
        // Every row has a cross, and right beside where the AI points is one for something else.
        "crosses" => {
            let row = |name: &str, top: i32| [text(name, [60, top + 4, 90, 18]), button("Stäng", [300, top, 26, 26])];
            Scene {
                windows: one(BROWSER, vec![page([row("Karta", 200), row("Musik", 240), row("Väder", 280)].concat().into_iter().chain([button("Stäng meddelandet", [340, 200, 26, 26])]).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("Stäng", "Musik", (310, 252), [300, 240, 26, 26]),
                    finds_beside("Stäng", "Musik", (352, 230), [300, 240, 26, 26]),
                    finds_beside("Stäng", "Väder", (330, 270), [300, 280, 26, 26]),
                ],
            }
        }
        // Close to each other, so that the heading of one is right below the link of the one before.
        "news_in_a_column" => {
            let news = |name: &str, top: i32| [text(name, [60, top, 200, 24]), thing(UIA_HyperlinkControlTypeId, "Läs mer", [60, top + 150, 60, 20], vec![])];
            let link = |n: i32| [60, 190 + 180 * n, 60, 20];
            Scene {
                windows: one(BROWSER, vec![page([news("Snö i norr", 40), news("Bron byggs om", 220), news("Fler tåg", 400)].concat())]),
                written: vec![],
                wants: vec![
                    finds_beside("Läs mer", "Snö i norr", (90, 200), link(0)),
                    finds_beside("Läs mer", "Bron byggs om", (90, 380), link(1)),
                    finds_beside("Läs mer", "Fler tåg", (110, 576), link(2)),
                    Want { at_once: false, ..finds_beside("Läs mer", "Fler tåg", (90, 200), link(2)) },
                ],
            }
        }
        // A field to search in, and the button beside it. Only that one is called just “Sök”.
        "field_and_button" => {
            let (field, press) = ([300, 120, 300, 40], [610, 120, 70, 40]);
            let long = [20, 400, 700, 40];
            Scene {
                windows: one(BROWSER, vec![page(vec![
                    thing(UIA_EditControlTypeId, "Sök på Wikipedia", field, vec![]),
                    button("Sök", press),
                    // A button far away in the same row, and a link in the menu above.
                    thing(UIA_EditControlTypeId, "Hitta i boken", long, vec![]),
                    button("Hitta", [730, 400, 70, 40]),
                    thing(UIA_EditControlTypeId, "Kunder och orter", [20, 560, 300, 40], vec![]),
                    thing(UIA_HyperlinkControlTypeId, "Kunder", [40, 500, 60, 20], vec![]),
                ])]),
                written: vec![written("Sök på Wikipedia", 320, 133), written("Sök", 633, 133)],
                wants: vec![
                    never_beside("Sök", (540, 136), press),
                    finds("Sök", (640, 140), press),
                    finds("Sök", (720, 140), press),
                    finds("Sök på Wikipedia", (400, 140), field),
                    finds("Hitta", (120, 420), long),
                    never_beside("Hitta", (600, 420), [730, 400, 70, 40]),
                    finds("Kunder", (150, 580), [20, 560, 300, 40]),
                    Want { exact: true, ..finds("Sök", (640, 140), press) },
                ],
            }
        }
        // An icon on every row, and a button with only that word above them.
        "bins" => {
            let bin = |name: &str, top: i32| button(&format!("Delete {name}"), [800, top + 5, 30, 30]);
            Scene {
                windows: one(BROWSER, vec![page(vec![button("Delete", [700, 150, 80, 30]), bin("Budget 2026", 200), bin("Budget 2027", 240), bin("Protokoll", 280)])]),
                written: vec![written("Delete", 716, 158)],
                wants: vec![
                    never_beside("Delete", (815, 260), [800, 245, 30, 30]),
                    Want { exact: true, ..finds("Delete", (815, 260), [800, 245, 30, 30]) },
                    finds("Delete", (740, 165), [700, 150, 80, 30]),
                    finds("trash can", (740, 165), [700, 150, 80, 30]),
                    never_beside("trash can", (815, 260), [800, 245, 30, 30]),
                ],
            }
        }
        // The menu on a tab in a browser, one in a mail program, and “Arkiv” in Notepad. The AI
        // points a little too low, at the row below the one that it means.
        "menus" => {
            let row = |name: &str, left: i32, top: i32| thing(UIA_MenuItemControlTypeId, name, [left, top, 260, 32], vec![]);
            Scene {
                windows: one(EXPLORER, vec![
                    row("Uppdatera", 300, 168), row("Stäng", 300, 200), row("Stäng andra flikar", 300, 232), row("Stäng flikar till höger", 300, 264),
                    row("Delete", 620, 200), row("Delete all", 620, 232), row("Archive", 620, 264),
                    row("Skriv ut", 20, 168), row("Stäng flik", 20, 200), row("Stäng fönster", 20, 232), row("Avsluta", 20, 264),
                ]),
                written: vec![],
                wants: vec![
                    never_beside("Stäng flik", (150, 236), [20, 200, 260, 32]),
                    never_beside("Stäng", (430, 236), [300, 200, 260, 32]),
                    never_beside("Delete", (750, 236), [620, 200, 260, 32]),
                ],
            }
        }
        // Two buttons in one row, with the AI a little too far to the side.
        "neighbours" => {
            let (update, all) = ([300, 200, 90, 32], [398, 200, 110, 32]);
            Scene {
                windows: one(EXPLORER, vec![button("Uppdatera", update), button("Uppdatera alla", all)]),
                written: vec![written("Uppdatera", 310, 209), written("Uppdatera alla", 405, 209)],
                wants: vec![never_beside("Uppdatera", (405, 216), update)],
            }
        }
        // A button that says “Stäng” is no cross, and there is only one.
        "dialog" => {
            let (save, close) = ([480, 540, 90, 32], [580, 540, 90, 32]);
            let mut things = corner(700, 200);
            things.extend([button("Spara", save), button("Stäng", close)]);
            let mut windows = one(EXPLORER, corner(1000, 0));
            windows.push(Window { class: "#32770", place: [300, 200, 400, 400], things });
            Scene {
                windows,
                written: vec![written("Spara", 505, 549), written("Stäng", 605, 549)],
                wants: vec![
                    finds("Stäng", (625, 556), close),
                    finds("Stäng", (690, 556), close),
                    finds("Stäng", (780, 560), close),
                    Want { at: None, ..finds("Stäng", (0, 0), close) },
                ],
            }
        }
        // The details in File Explorer. Each column in a row is a thing of its own, and a
        // file can only be dragged by its name. From the rest of the row, one selects.
        "files" => {
            let row = |name: &str, top: i32| {
                let column = |name: &str, left: i32, width: i32| thing(UIA_EditControlTypeId, name, [left, top, width, 24], vec![]);
                let columns = vec![column("Namn", 220, 300), column("Ändringsdatum", 520, 140), column("Typ", 660, 140), column("Storlek", 800, 100)];
                thing(UIA_ListItemControlTypeId, name, [200, top, 700, 24], columns)
            };
            let name = [240, 229, 56, 14];
            let drag = |at| Want { drag: true, ..finds("rapport", at, name) };
            Scene {
                windows: one(EXPLORER, vec![row("budget", 200), row("rapport", 224), row("semester", 248)]),
                written: vec![written("budget", 240, 205), written("rapport", 240, 229), written("semester", 240, 253)],
                wants: vec![
                    finds("rapport", (260, 236), [220, 224, 300, 24]),
                    finds("rapport", (600, 240), [200, 224, 700, 24]),
                    drag((260, 236)),
                    drag((400, 236)),
                    drag((600, 240)),
                ],
            }
        }
        // Rows with names of their own, and a box or a switch in them.
        "rows" => {
            let (tick, switch) = ([210, 214, 32, 32], [830, 415, 50, 30]);
            let (milk, notices) = ([200, 200, 700, 60], [200, 400, 700, 60]);
            Scene {
                windows: one("ApplicationFrameWindow", vec![
                    thing(UIA_ListItemControlTypeId, "Köp mjölk", milk, vec![
                        thing(UIA_CheckBoxControlTypeId, "Slutför uppgiften", tick, vec![]),
                        text("Köp mjölk", [260, 220, 90, 20]),
                    ]),
                    thing(UIA_ListItemControlTypeId, "Aviseringar", notices, vec![text("Aviseringar", [220, 420, 90, 20]), button("", switch)]),
                ]),
                written: vec![written("Köp mjölk", 260, 222), written("Aviseringar", 220, 422)],
                wants: vec![
                    finds("Köp mjölk", (226, 230), tick),
                    closely(finds("Köp mjölk", (226, 230), tick)),
                    finds("Köp mjölk", (300, 230), milk),
                    finds("Köp mjölk", (700, 230), milk),
                    never_beside("Aviseringar", (855, 430), switch),
                    closely(finds("Aviseringar", (855, 430), switch)),
                ],
            }
        }
        "icon_and_heading" => {
            let (icon, path) = ([20, 200, 56, 56], [500, 300, 120, 20]);
            let things = vec![
                thing(UIA_HyperlinkControlTypeId, "Hem", icon, vec![]),
                text("Hem", [110, 130, 40, 24]),
                // Where the page is, and its heading right above.
                thing(UIA_HyperlinkControlTypeId, "Kontorsstolar", path, vec![text("Kontorsstolar", path)]),
                text("Kontorsstolar", [440, 250, 330, 44]),
                // The same words far away in the menu.
                thing(UIA_HyperlinkControlTypeId, "Om oss", [20, 560, 60, 20], vec![]),
                text("Om oss", [600, 560, 60, 20]),
            ];
            Scene {
                windows: one(BROWSER, vec![page(things)]),
                written: vec![written("Hem", 110, 132), written("Kontorsstolar", 502, 303)],
                wants: vec![
                    finds("Hem", (48, 228), icon),
                    finds("Hem", (90, 250), icon),
                    never_beside("Kontorsstolar", (760, 314), path),
                    finds("Kontorsstolar", (560, 310), path),
                    finds("Kontorsstolar", (640, 316), path),
                    finds("Om oss", (700, 572), [600, 560, 60, 20]),
                ],
            }
        }
        // A list on a page where the rows have no names, only words in them, and a menu to the
        // left with some of the same words.
        "folders" => {
            let row = |name: &str, top: i32| thing(UIA_ListItemControlTypeId, "", [300, top, 650, 48], vec![text(name, [360, top + 14, 70, 20])]);
            let link = |name: &str, top: i32| thing(UIA_HyperlinkControlTypeId, name, [20, top, 250, 40], vec![text(name, [40, top + 10, 70, 20])]);
            let things = vec![link("Hem", 200), link("Bilder", 240), link("Musik", 280), row("Arkiv", 200), row("Bilder", 248), row("Recept", 296)];
            let (pictures, recipes) = ([300, 248, 650, 48], [300, 296, 650, 48]);
            Scene {
                windows: one(BROWSER, vec![page(things)]),
                written: vec![written("Bilder", 40, 252), written("Bilder", 360, 264), written("Arkiv", 360, 216), written("Recept", 360, 312)],
                wants: vec![
                    finds("Bilder", (390, 272), pictures),
                    finds("Bilder", (350, 270), pictures),
                    Want { exact: true, ..finds("Bilder", (390, 272), pictures) },
                    finds("Recept", (390, 320), recipes),
                    finds("Bilder", (90, 260), [20, 240, 250, 40]),
                ],
            }
        }
        // The buttons in a dialog have no names, and the window behind has one with the same
        // words.
        "no_names" => {
            let nameless = |name: &str, left: i32| thing(UIA_ButtonControlTypeId, "", [left, 460, 100, 32], vec![text(name, [left + 30, 468, 48, 16])]);
            let mut windows = one("HwndWrapper", vec![button("Spara", [350, 380, 80, 30]), button("Öppna", [450, 380, 80, 30])]);
            windows.push(Window { class: "HwndWrapper", place: [440, 430, 450, 250], things: vec![nameless("Spara", 600), nameless("Avbryt", 720)] });
            let save = [600, 460, 100, 32];
            Scene {
                windows,
                written: vec![written("Spara", 360, 388), written("Öppna", 460, 388), written("Spara", 630, 469), written("Avbryt", 750, 469)],
                wants: vec![
                    finds("Spara", (650, 476), save),
                    finds("Avbryt", (770, 476), [720, 460, 100, 32]),
                    Want { exact: true, ..finds("Spara", (650, 476), save) },
                ],
            }
        }
        // An open folder is as high as all that is in it.
        "tree" => {
            let leaf = |name: &str, top: i32| thing(UIA_TreeItemControlTypeId, name, [60, top, 280, 30], vec![text(name, [90, top + 6, 80, 18])]);
            let mut inside = vec![text("Ekonomi", [60, 206, 80, 18])];
            inside.extend(["Avtal", "Fakturor", "Kvitton", "Offerter"].iter().enumerate().map(|(i, name)| leaf(name, 230 + 30 * i as i32)));
            let folder = [40, 200, 300, 30];
            let mut all = vec![written("Ekonomi", 60, 208)];
            all.extend(["Avtal", "Fakturor", "Kvitton", "Offerter"].iter().enumerate().map(|(i, name)| written(name, 90, 238 + 30 * i as i32)));
            Scene {
                windows: one(BROWSER, vec![page(vec![thing(UIA_TreeItemControlTypeId, "Ekonomi", [40, 200, 300, 150], inside)])]),
                written: all,
                wants: vec![finds("Ekonomi", (100, 215), folder), finds("Ekonomi", (400, 215), folder), finds("Ekonomi", (100, 240), folder), finds("Kvitton", (120, 280), [60, 290, 280, 30])],
            }
        }
        // Names that are nearly the same, with the AI one row off, and fields with their words
        // above them.
        "names" => {
            let row = |kind, name: &str, left: i32, top: i32| thing(kind, name, [left, top, 200, 30], vec![]);
            let (menu, file, picture) = (UIA_MenuItemControlTypeId, UIA_ListItemControlTypeId, UIA_ListItemControlTypeId);
            let things = vec![
                row(menu, "Kopiera", 20, 100),
                row(menu, "Kopiera länk", 20, 130),
                row(menu, "Ta bort", 20, 160),
                row(menu, "Ta bort rad", 20, 190),
                row(file, "faktura", 250, 100),
                row(file, "faktura (1)", 250, 130),
                row(file, "faktura (2)", 250, 160),
                row(picture, "Skärmbild 2026-12-01", 480, 100),
                row(picture, "Skärmbild 2026-12-02", 480, 130),
                text("Telefonnummer", [20, 474, 104, 16]),
                thing(UIA_EditControlTypeId, "070-123 45 67", [20, 500, 400, 32], vec![]),
                text("Ort", [20, 550, 24, 16]),
                thing(UIA_EditControlTypeId, "", [20, 576, 400, 32], vec![]),
            ];
            Scene {
                windows: one(BROWSER, vec![page(things)]),
                written: vec![
                    written("Kopiera", 30, 108), written("Kopiera länk", 30, 138), written("Ta bort", 30, 168), written("Ta bort rad", 30, 198),
                    written("faktura", 260, 108), written("faktura (1)", 260, 138), written("faktura (2)", 260, 168),
                    written("Skärmbild 2026-12-01", 490, 108), written("Skärmbild 2026-12-02", 490, 138),
                    written("Telefonnummer", 20, 475), written("070-123 45 67", 30, 509), written("Ort", 20, 551),
                    // Only pictures of words, as in a program that tells nothing.
                    written("Årsredovisning 2024", 720, 108), written("Årsredovisning 2025", 720, 138), written("Öppna Exportera för att spara", 720, 400),
                ],
                wants: vec![
                    finds("Kopiera länk", (120, 114), [20, 130, 200, 30]),
                    finds("Ta bort rad", (120, 174), [20, 190, 200, 30]),
                    finds("faktura (2)", (350, 144), [250, 160, 200, 30]),
                    // Is it “faktura (1)”, where it points, or the row above?
                    never_beside("faktura", (350, 144), [250, 100, 200, 30]),
                    finds("faktura", (350, 114), [250, 100, 200, 30]),
                    finds("Skärmbild 2026-12-02", (580, 114), [480, 130, 200, 30]),
                    finds("Telefonnummer", (220, 516), [20, 500, 400, 32]),
                    finds("Ort", (220, 592), [20, 576, 400, 32]),
                    finds("Årsredovisning 2025", (780, 114), [720, 138, 160, 14]),
                    never_beside("Exportera", (760, 300), NOWHERE),
                ],
            }
        }
        // The AI means the tab, and points at the cross on it.
        "tabs" => {
            let tab = |name: &str, left: i32| thing(UIA_TabItemControlTypeId, name, [left, 0, 300, 44], vec![button("Stäng", [left + 260, 10, 24, 24])]);
            Scene {
                windows: one(BROWSER, vec![tab("Nyheter", 10), tab("Väder", 310)]),
                written: vec![written("Nyheter", 50, 14), written("Väder", 350, 14)],
                wants: vec![
                    finds("Nyheter", (282, 22), [10, 0, 260, 44]),
                    finds("Väder", (582, 22), [310, 0, 260, 44]),
                    finds("X", (560, 22), [570, 10, 24, 24]),
                    // Which tab to close. It points at the cross on the other one, or between them.
                    finds_beside("X", "Väder", (560, 22), [570, 10, 24, 24]),
                    Want { at_once: false, ..finds_beside("X", "Nyheter", (582, 22), [270, 10, 24, 24]) },
                    Want { at_once: false, ..finds_beside("krysset", "Nyheter", (560, 22), [270, 10, 24, 24]) },
                    never_beside("Stäng fliken Nyheter", (582, 22), [270, 10, 24, 24]),
                    // No tab is called that.
                    Want { at_once: false, ..finds_beside("X", "Sport", (440, 22), NOWHERE) },
                ],
            }
        }
        "signs" => {
            let (cross, more, plus) = ([400, 300, 32, 32], [500, 400, 32, 32], [600, 500, 32, 32]);
            Scene {
                windows: one(EXPLORER, vec![button("Stäng", cross), button("Fler alternativ", more), button("+", plus)]),
                written: vec![],
                wants: vec![finds("×", (370, 316), cross), finds("⋮", (460, 416), more), finds("+", (560, 516), plus)],
            }
        }
        // Its keys are called what one says. An AI may point a little beside them.
        "calculator" => {
            const KEYS: [[&str; 4]; 6] = [
                ["Procent", "Rensa post", "Rensa", "Backsteg"],
                ["Reciprok", "Kvadrat", "Kvadratrot", "Dividera med"],
                ["Sju", "Åtta", "Nio", "Multiplicera med"],
                ["Fyra", "Fem", "Sex", "Minus"],
                ["Ett", "Två", "Tre", "Plus"],
                ["Positivt negativt", "Noll", "Decimaltecken", "Lika med"],
            ];
            let place = |name: &str| {
                let at = KEYS.iter().flatten().position(|key| *key == name).unwrap() as i32;
                [300 + at % 4 * 80, 300 + at / 4 * 52, 78, 50]
            };
            let mut things = corner(620, 200);
            things.push(text("Skärmen visar 7", [300, 240, 318, 50]));
            things.extend(KEYS.iter().flatten().map(|name| button(name, place(name))));
            let written_on = [
                ("7", "Sju"), ("8", "Åtta"), ("0", "Noll"), ("×", "Multiplicera med"), ("x", "Multiplicera med"), ("÷", "Dividera med"),
                ("−", "Minus"), ("+", "Plus"), ("=", "Lika med"), ("%", "Procent"), (",", "Decimaltecken"), ("√", "Kvadratrot"), ("x²", "Kvadrat"),
            ];
            let mut wants: Vec<Want> = written_on
                .into_iter()
                .flat_map(|(words, name)| {
                    let key = place(name);
                    let (x, y) = (key[0] + 39, key[1] + 25);
                    // In the middle, and across the edge to the next key.
                    [(x, y), (x - 45, y + 5)].map(|at| finds(words, at, key))
                })
                .collect();
            // The one in the corner of the window closes it.
            wants.push(finds("×", (597, 218), [574, 200, 46, 36]));
            Scene { windows: one(EXPLORER, things), written: vec![written("7", 590, 260)], wants }
        }
        // The same picture on every row, and each has a name of its own.
        "trash" => {
            let row = |name: &str, top: i32| {
                let inside = vec![text(name, [220, top + 10, 120, 20]), button(&format!("Ta bort {name}"), [800, top + 5, 30, 30])];
                thing(UIA_ListItemControlTypeId, name, [200, top, 700, 40], inside)
            };
            let bin = |top: i32| [800, top + 5, 30, 30];
            Scene {
                windows: one(BROWSER, vec![page(vec![row("Budget 2026", 200), row("Budget 2027", 240), row("Protokoll", 280)])]),
                written: vec![written("Budget 2026", 220, 212), written("Budget 2027", 220, 252), written("Protokoll", 220, 292)],
                wants: vec![
                    finds("papperskorgen", (815, 260), bin(240)),
                    finds("trash can icon", (850, 262), bin(240)),
                    never_beside("trash can", (850, 240), NOWHERE),
                    finds("Budget 2027", (815, 260), [200, 240, 600, 40]),
                ],
            }
        }
        // An AI reads better than it measures, so the exact words win over what is nearer.
        "save" => Scene {
            windows: one(EXPLORER, vec![button("Spara", [100, 100, 80, 30]), button("Spara som", [190, 100, 110, 30]), button("Sök", [600, 100, 30, 30])]),
            written: vec![written("Spara", 120, 108), written("Spara som", 200, 108)],
            wants: vec![finds("Spara", (330, 115), [100, 100, 80, 30]), finds("Spara som", (330, 115), [190, 100, 110, 30]), finds("förstoringsglaset", (660, 118), [600, 100, 30, 30])],
        },
        // A small button for the link right after each name, and “Kopiera” among the others at
        // the end of the row. Two more are for all of the page.
        "copy_and_copy_link" => {
            let row = |(i, name): (usize, &&str)| {
                let (top, wide) = (200 + 40 * i as i32, 8 * name.len() as i32);
                let cell = |left: i32, width: i32, inside: Vec<Thing>| thing(UIA_DataItemControlTypeId, "", [left, top, width, 40], inside);
                let first = vec![text(name, [40, top + 11, wide, 18]), button("Kopiera länk", [48 + wide, top + 8, 24, 24])];
                let last = vec![button("Öppna", [300, top + 5, 70, 30]), button("Kopiera", [380, top + 5, 80, 30]), button("Ta bort", [470, top + 5, 80, 30])];
                thing(UIA_DataItemControlTypeId, "", [20, top, 600, 40], vec![cell(20, 260, first), cell(280, 340, last)])
            };
            let copy = |n: i32| [380, 205 + 40 * n, 80, 30];
            Scene {
                windows: one(BROWSER, vec![page(["budget.xlsx", "rapport.docx", "protokoll.docx", "avtal.pdf", ""].iter().enumerate().map(row).chain([button("Kopiera mappen", [700, 120, 120, 30]), button("Kopiera allt", [840, 120, 100, 30])]).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("Kopiera", "rapport.docx", (420, 260), copy(1)),
                    // Just beside it, and one row off.
                    finds_beside("Kopiera", "rapport.docx", (464, 264), copy(1)),
                    finds_beside("Kopiera", "rapport.docx", (420, 300), copy(1)),
                    Want { exact: true, ..finds_beside("Kopiera", "rapport.docx", (420, 260), copy(1)) },
                    // At a file whose name can't be seen.
                    Want { at_once: false, ..finds_beside("Kopiera", "rapport.docx", (420, 380), copy(1)) },
                    // The small one has a name of its own. But an AI only sees a picture there, so
                    // nobody can tell which one it means until it has looked closer.
                    finds_beside("Kopiera länk", "rapport.docx", (156, 260), [144, 248, 24, 24]),
                    Want { at_once: false, ..finds_beside("Kopiera", "rapport.docx", (156, 260), NOWHERE) },
                    Want { exact: true, ..finds_beside("Kopiera", "rapport.docx", (156, 260), [144, 248, 24, 24]) },
                ],
            }
        }
        // A pencil for the picture beside each name, and one for the person at the end of the row.
        "two_pencils" => {
            let row = |(i, name): (usize, &&str)| {
                let (top, wide) = (200 + 40 * i as i32, 8 * name.len() as i32);
                let cell = |left: i32, width: i32, inside: Vec<Thing>| thing(UIA_DataItemControlTypeId, "", [left, top, width, 40], inside);
                let icon = |name: &str, left: i32| button(name, [left, top + 8, 24, 24]);
                let first = vec![text(name, [40, top + 11, wide, 18]), icon("Redigera bild", 48 + wide)];
                thing(UIA_DataItemControlTypeId, "", [20, top, 600, 40], vec![cell(20, 260, first), cell(280, 340, vec![icon("Visa", 300), icon("Redigera", 340), icon("Ta bort", 380)])])
            };
            let edit = |n: i32| [340, 208 + 40 * n, 24, 24];
            Scene {
                windows: one(BROWSER, vec![page(["Anna Lind", "Bo Strand", "Karin Ek", "Omar Haddad", ""].iter().enumerate().map(row).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("pencil icon", "Karin Ek", (352, 300), edit(2)),
                    finds_beside("pencil icon", "Karin Ek", (352, 340), edit(2)),
                    // At somebody without a name.
                    Want { at_once: false, ..finds_beside("pencil icon", "Karin Ek", (352, 380), edit(2)) },
                    Want { exact: true, ..finds_beside("pencil icon", "Karin Ek", (352, 300), edit(2)) },
                ],
            }
        }
        // The same on cards, where the one for the person is at the bottom.
        "pencils_on_cards" => {
            let card = |(i, name): (usize, &&str)| {
                let left = 40 + 310 * i as i32;
                let head = thing(UIA_GroupControlTypeId, "", [left, 150, 290, 60], vec![text(name, [left + 12, 165, 90, 24]), button("Redigera bild", [left + 110, 164, 26, 26])]);
                thing(UIA_GroupControlTypeId, "", [left, 150, 290, 260], vec![head, text("Säljare i Luleå", [left + 12, 230, 120, 18]), button("Redigera", [left + 12, 360, 90, 32])])
            };
            let edit = |n: i32| [52 + 310 * n, 360, 90, 32];
            Scene {
                windows: one(BROWSER, vec![page(["Anna Lind", "Karin Ek", "Omar Haddad"].iter().enumerate().map(card).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("Redigera", "Karin Ek", (407, 376), edit(1)),
                    finds_beside("pencil icon", "Karin Ek", (407, 376), edit(1)),
                    // At the card beside hers.
                    Want { at_once: false, ..finds_beside("Redigera", "Karin Ek", (97, 376), edit(1)) },
                    finds_beside("Redigera bild", "Karin Ek", (473, 176), [460, 164, 26, 26]),
                ],
            }
        }
        // Pages without boxes. Here, a longer text is level with the button for something else.
        "flat_sections" => {
            let section = |(i, name): (usize, &&str)| {
                let top = 110 + 110 * i as i32;
                [text(name, [40, top, 80, 22]), text("Senast ändrat i maj", [40, top + 30, 150, 18]), button("Ta bort", [500, top + 24, 90, 30])]
            };
            let panel = [text("Om Integritet", [700, 127, 104, 22]), button("Ta bort", [940, 121, 32, 32])];
            Scene {
                windows: one(BROWSER, vec![page(["Profil", "Betalning", "Integritet"].iter().enumerate().flat_map(section).chain(panel).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("Ta bort", "Integritet", (545, 369), [500, 354, 90, 30]),
                    Want { exact: true, ..finds_beside("Ta bort", "Integritet", (545, 369), [500, 354, 90, 30]) },
                    finds_beside("Ta bort", "Om Integritet", (956, 137), [940, 121, 32, 32]),
                ],
            }
        }
        // The name in the menu is level with a button on another card, and a card in the column
        // beside hers has its button at a height between her name and hers.
        "flat_cards" => {
            let card = |(name, left, top, below): (&str, i32, i32, i32)| [text(name, [left, top, 72, 20]), button("Ta bort", [left, below, 90, 30])];
            let cards = [("Omar Haddad", 312, 120, 323), ("Bo Strand", 652, 120, 250), ("Lina Berg", 652, 363, 547), ("Petra Sund", 312, 380, 455)];
            let menu = ["Omar Haddad", "Lina Berg", "Petra Sund"].iter().enumerate().map(|(i, name)| thing(UIA_HyperlinkControlTypeId, name, [30, 290 + 36 * i as i32, 90, 20], vec![]));
            let hers = [652, 547, 90, 30];
            Scene {
                windows: one(BROWSER, vec![page(cards.into_iter().flat_map(card).chain(menu).collect())]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Ta bort", "Lina Berg", (697, 562), hers) },
                    Want { exact: true, ..finds_beside("Ta bort", "Lina Berg", (697, 562), hers) },
                ],
            }
        }
        // The heading is far above the button on its card, and a longer one is level with another.
        "flat_high_cards" => {
            let card = |(i, name): (usize, &&str)| {
                let left = 40 + 250 * i as i32;
                [text(name, [left, 120, 80, 20]), text("En rad om det här", [left, 146, 140, 18]), button("Ta bort", [left, 260, 90, 30])]
            };
            let panel = [text("Om Lösenord", [760, 186, 88, 22]), button("Ta bort", [940, 180, 32, 32])];
            Scene {
                windows: one(BROWSER, vec![page(["Profil", "Lösenord", "Språk"].iter().enumerate().flat_map(card).chain(panel).collect())]),
                written: vec![],
                wants: vec![finds_beside("Ta bort", "Lösenord", (335, 275), [290, 260, 90, 30]), finds_beside("Ta bort", "Lösenord", (390, 278), [290, 260, 90, 30])],
            }
        }
        // The button is in the corner of a picture, and the name below that. Something else is
        // written on the picture.
        "flat_names_below" => {
            let card = |(name, left, top): (&str, i32, i32)| [button("Ta bort", [left + 232, top, 28, 28]), text(name, [left, top + 124, 72, 20])];
            let cards = [("Profil", 212, 116), ("Betalning", 512, 116), ("Språk", 212, 326), ("Lösenord", 512, 326), ("Enheter", 212, 536)];
            let panel = [text("Lösenord", [810, 147, 72, 22]), button("Ta bort", [940, 141, 32, 32]), text("Nytt den här veckan", [600, 330, 130, 20])];
            let its = [744, 326, 28, 28];
            Scene {
                windows: one(BROWSER, vec![page(cards.into_iter().flat_map(card).chain(panel).collect())]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Ta bort", "Lösenord", (758, 340), its) },
                    Want { exact: true, ..finds_beside("Ta bort", "Lösenord", (758, 340), its) },
                ],
            }
        }
        // Her name in a list is level with the button of another section, and hers says more.
        "flat_about_her" => {
            let section = |(i, name): (usize, &&str)| {
                let top = 141 + 140 * i as i32;
                [text(name, [320, top, 8 * name.len() as i32, 22]), button("Fler alternativ", [320, top + 60, 90, 30])]
            };
            let list = ["Karin Ek", "Bo Strand", "Petra Sund", "Sven Ås"].iter().enumerate().map(|(i, name)| text(name, [30, 203 + 47 * i as i32, 72, 18]));
            let hers = [320, 341, 90, 30];
            Scene {
                windows: one(BROWSER, vec![page(["Anna Lind", "Om Karin Ek", "Omar Haddad"].iter().enumerate().flat_map(section).chain(list).collect())]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Fler alternativ", "Karin Ek", (365, 356), hers) },
                    Want { exact: true, ..finds_beside("Fler alternativ", "Karin Ek", (365, 356), hers) },
                ],
            }
        }
        // The same with only one row.
        "a_single_row" => {
            let bin = [800, 205, 30, 30];
            let row = thing(UIA_ListItemControlTypeId, "", [200, 200, 700, 40], vec![text("Karin Ek", [220, 210, 90, 20]), button("Ta bort 1042", bin)]);
            let list = thing(UIA_GroupControlTypeId, "", [200, 200, 700, 90], vec![row, button("Ta bort", [720, 250, 80, 30])]);
            Scene {
                windows: one(BROWSER, vec![page(vec![button("Ta bort", [720, 150, 80, 30]), list])]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Ta bort", "Karin Ek", (815, 220), bin) },
                    Want { at_once: false, ..finds_beside("trash can", "Karin Ek", (815, 220), bin) },
                    Want { exact: true, ..finds_beside("Ta bort", "Karin Ek", (815, 220), bin) },
                    Want { exact: true, ..finds_beside("trash can", "Karin Ek", (815, 220), bin) },
                ],
            }
        }
        // His name is in the list and above a section, and the button there is nearer to it.
        "flat_list_and_section" => {
            let (listed, section) = ([220, 170, 24, 24], [320, 200, 90, 30]);
            let things = vec![text("Omar Haddad", [30, 150, 88, 18]), button("Ta bort", listed), text("Omar Haddad", [320, 140, 88, 22]), button("Ta bort", section), text("Petra Sund", [320, 280, 80, 22]), button("Ta bort", [320, 340, 90, 30])];
            Scene {
                windows: one(BROWSER, vec![page(things)]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Ta bort", "Omar Haddad", (232, 182), listed) },
                    Want { at_once: false, ..finds_beside("Ta bort", "Omar Haddad", (213, 184), listed) },
                    finds_beside("Ta bort", "Omar Haddad", (365, 215), section),
                ],
            }
        }
        // What is asked for says more on the page than in the menu, where it's a bit above the
        // button of another section.
        "a_menu_beside_sections" => {
            let menu = ["Språk", "Profil", "Enheter"].iter().enumerate().map(|(i, name)| thing(UIA_HyperlinkControlTypeId, name, [30, 224 + 36 * i as i32, 60, 20], vec![]));
            let section = |(i, name): (usize, &&str)| {
                let top = 140 + 180 * i as i32;
                thing(UIA_GroupControlTypeId, "", [300, top, 600, 170], vec![text(name, [320, top + 6, 8 * name.len() as i32, 22]), text("Senast ändrat i maj", [320, top + 36, 150, 18]), button("Redigera", [320, top + 66, 90, 30])])
            };
            Scene {
                windows: one(BROWSER, vec![page(menu.chain(["Språk", "Enheter", "Profil, uppdaterad i dag"].iter().enumerate().map(section)).collect())]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Redigera", "Profil", (365, 401), [320, 566, 90, 30]) },
                    finds_beside("Redigera", "Profil", (365, 581), [320, 566, 90, 30]),
                    finds_beside("Redigera", "Enheter", (365, 401), [320, 386, 90, 30]),
                ],
            }
        }
        // “Spara” is a part of a larger button that says more.
        "a_button_in_another" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 200 + 40 * i as i32;
                let both = thing(UIA_SplitButtonControlTypeId, "Spara som kopia", [600, top + 5, 130, 30], vec![button("Spara", [600, top + 5, 90, 30])]);
                thing(UIA_ListItemControlTypeId, "", [20, top, 900, 40], vec![text(name, [40, top + 11, 100, 18]), both])
            };
            let save = [600, 245, 90, 30];
            Scene {
                windows: one(BROWSER, vec![page(["budget.xlsx", "rapport.docx", "avtal.pdf"].iter().enumerate().map(row).collect())]),
                written: vec![],
                wants: vec![finds_beside("Spara", "rapport.docx", (645, 260), save), finds_beside("Spara", "rapport.docx", (645, 300), save)],
            }
        }
        // The buttons come first on each row, close to the menu where the same names are.
        "buttons_close_to_the_menu" => {
            let menu = ["Karin Ek", "Bo Strand", "Omar Haddad"].iter().enumerate().map(|(i, name)| thing(UIA_HyperlinkControlTypeId, name, [30, 272 + 36 * i as i32, 90, 20], vec![]));
            let row = |(i, name): (usize, &&str)| {
                let top = 175 + 36 * i as i32;
                thing(UIA_DataItemControlTypeId, "", [160, top, 740, 36], vec![button("Redigera", [170, top + 6, 80, 24]), text(name, [262, top + 9, 90, 18])])
            };
            let hers = [170, 181 + 36 * 4, 80, 24];
            Scene {
                windows: one(BROWSER, vec![page(menu.chain(["Anna Lind", "Bo Strand", "Omar Haddad", "Petra Sund", "Karin Ek", "Sven Ås"].iter().enumerate().map(row)).collect())]),
                written: vec![],
                wants: vec![finds_beside("Redigera", "Karin Ek", (210, 337), hers), finds_beside("Redigera", "Karin Ek", (210, 301), hers)],
            }
        }
        // Just her name is in the menu, and her row says more. The AI points two rows further down.
        // On the second page, it's the same name, and the rows have no boxes.
        "just_her_name_in_the_menu" | "a_menu_and_a_flat_table" => {
            let flat = name == "a_menu_and_a_flat_table";
            let menu = ["Karin Ek", "Bo Strand", "Omar Haddad"].iter().enumerate().map(|(i, name)| thing(UIA_HyperlinkControlTypeId, name, [30, 272 + 36 * i as i32, 90, 20], vec![]));
            let row = |(i, name): (usize, &&str)| {
                let top = 175 + 36 * i as i32;
                let inside = vec![text(name, [232, top + 9, 8 * name.len() as i32, 18]), button("Redigera", [860, top + 6, 80, 24])];
                if flat { inside } else { vec![thing(UIA_DataItemControlTypeId, "", [220, top, 740, 36], inside)] }
            };
            let hers = if flat { "Karin Ek" } else { "Karin Ek (du)" };
            let edit = |n: i32| [860, 181 + 36 * n, 80, 24];
            Scene {
                windows: one(BROWSER, vec![page(menu.chain(["Anna Lind", "Bo Strand", "Omar Haddad", "Petra Sund", hers, "Sven Ås", "Vera Holm"].iter().enumerate().flat_map(row)).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("Redigera", "Karin Ek", (900, 337), edit(4)),
                    finds_beside("Redigera", "Karin Ek", (900, 409), edit(4)),
                    finds_beside("Redigera", "Petra Sund", (900, 409), edit(3)),
                ],
            }
        }
        // The one that is chosen in the list has a button below her name, and she is in the table, too.
        "one_is_chosen" => {
            let (listed, row) = ([220, 228, 24, 24], [860, 305, 80, 30]);
            let chosen = thing(UIA_ListItemControlTypeId, "", [20, 200, 240, 56], vec![text("Karin Ek", [30, 208, 64, 18]), text("Hej, hur går det?", [30, 230, 130, 16]), button("Ta bort", listed)]);
            let other = thing(UIA_ListItemControlTypeId, "", [20, 256, 240, 56], vec![text("Bo Strand", [30, 264, 72, 18])]);
            let person = |name: &str, top: i32| thing(UIA_DataItemControlTypeId, "", [300, top, 660, 40], vec![text(name, [312, top + 11, 90, 18]), button("Ta bort", [860, top + 5, 80, 30])]);
            Scene {
                windows: one(BROWSER, vec![page(vec![chosen, other, person("Omar Haddad", 260), person("Karin Ek", 300)])]),
                written: vec![],
                wants: vec![
                    finds_beside("Ta bort", "Karin Ek", (232, 240), listed),
                    // A little beside it.
                    finds_beside("Ta bort", "Karin Ek", (214, 240), listed),
                    finds_beside("Ta bort", "Karin Ek", (900, 320), row),
                    finds_beside("Ta bort", "Karin Ek", (946, 320), row),
                ],
            }
        }
        // One person's card, with a button for the picture beside the name. On the second page, the
        // one for the address says what it's for, too.
        "one_profile" | "a_profile_with_more" => {
            let card = |left: i32, name: &str, head: Vec<Thing>, last: Thing| {
                let head = thing(UIA_GroupControlTypeId, "", [left, 150, 400, 60], [vec![text(name, [left + 12, 165, 90, 24])], head].concat());
                thing(UIA_GroupControlTypeId, "", [left, 150, 400, 260], vec![head, text("Storgatan 1", [left + 12, 230, 120, 18]), last])
            };
            let edit = [52, 360, 90, 32];
            let address = if name == "one_profile" { "Redigera" } else { "Redigera adress" };
            let hers = card(40, "Karin Ek", vec![button("Redigera bild", [160, 164, 26, 26])], button("Redigera", edit));
            Scene {
                windows: one(BROWSER, vec![page(vec![hers, card(480, "Adress", vec![], button(address, [492, 360, 120, 32])), button("Redigera", [860, 100, 90, 32])])]),
                written: vec![],
                wants: vec![
                    Want { at_once: name == "one_profile", ..finds_beside("Redigera", "Karin Ek", (97, 376), edit) },
                    Want { at_once: name == "one_profile", ..finds_beside("pencil icon", "Karin Ek", (182, 384), edit) },
                    Want { exact: true, ..finds_beside("Redigera", "Karin Ek", (97, 376), edit) },
                    finds_beside("Redigera bild", "Karin Ek", (173, 177), [160, 164, 26, 26]),
                ],
            }
        }
        // The only row, and only one button on it says more.
        "one_in_a_row" => {
            let cell = |left: i32, width: i32, inside: Vec<Thing>| thing(UIA_DataItemControlTypeId, "", [left, 300, width, 40], inside);
            let row = thing(UIA_DataItemControlTypeId, "", [20, 300, 600, 40], vec![
                cell(20, 260, vec![text("Karin Ek", [40, 311, 64, 18]), button("Redigera 1", [112, 308, 24, 24])]),
                cell(280, 340, vec![button("Redigera", [340, 305, 80, 30])]),
            ]);
            Scene {
                windows: one(BROWSER, vec![page(vec![button("Redigera", [860, 100, 90, 32]), button("Redigera 2", [860, 160, 90, 32]), row])]),
                written: vec![],
                wants: vec![finds_beside("Redigera", "Karin Ek", (380, 320), [340, 305, 80, 30]), finds_beside("Redigera", "Karin Ek", (436, 322), [340, 305, 80, 30])],
            }
        }
        // The heart and the word are on the same button.
        "hearts_with_words" => {
            let card = |(i, name): (usize, &&str)| {
                let left = 40 + 310 * i as i32;
                thing(UIA_GroupControlTypeId, "", [left, 150, 290, 260], vec![text(name, [left + 12, 340, 90, 20]), button("Spara", [left + 12, 370, 90, 32])])
            };
            let save = |n: i32| [52 + 310 * n, 370, 90, 32];
            Scene {
                windows: one(BROWSER, vec![page(["Stuga i Åre", "Villa i Lund", "Rum i Umeå"].iter().enumerate().map(card).collect())]),
                written: vec![],
                wants: vec![finds("heart icon", (407, 386), save(1)), finds_beside("heart icon", "Villa i Lund", (407, 386), save(1))],
            }
        }
        // “Följ oss på X”, right beside a cross.
        "a_letter" => Scene {
            windows: one(BROWSER, vec![page(vec![button("Stäng", [500, 100, 28, 28])])]),
            written: vec![[written("Följ oss på", 370, 108), written("X", 470, 108)].concat()],
            wants: vec![finds("X", (494, 114), [500, 100, 28, 28])],
        },
        // Each row has a button with its number, and there is one for all that are chosen above
        // the list, and one below it.
        "two_for_all" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 200 + 40 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [200, top, 700, 40], vec![text(name, [220, top + 10, 90, 20]), button(&format!("Ta bort {}", 1040 + i), [800, top + 5, 30, 30])])
            };
            let rows = ["Anna Lind", "Bo Strand", "Karin Ek", "Omar Haddad", "Petra Sund"].iter().enumerate().map(row);
            let list = thing(UIA_GroupControlTypeId, "", [200, 200, 700, 250], rows.chain([button("Ta bort", [720, 410, 80, 30])]).collect());
            let bin = [800, 285, 30, 30];
            Scene {
                windows: one(BROWSER, vec![page(vec![button("Ta bort", [720, 150, 80, 30]), list])]),
                written: vec![],
                wants: vec![
                    finds_beside("Ta bort", "Karin Ek", (815, 300), bin),
                    finds_beside("trash can", "Karin Ek", (838, 302), bin),
                    // One row off, and right at the one for all of them.
                    finds_beside("Ta bort", "Karin Ek", (815, 340), bin),
                    Want { at_once: false, ..finds_beside("Ta bort", "Karin Ek", (760, 425), bin) },
                    finds("Ta bort", (760, 425), [720, 410, 80, 30]),
                ],
            }
        }
        // She who is logged in is at the top, and in the list it says “(du)” after her name.
        "herself_in_the_list" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 340 + 40 * i as i32;
                let inside = vec![text(name, [60, top + 11, 8 * name.len() as i32, 18]), text("Säljare", [260, top + 11, 60, 18]), button("Redigera", [640, top + 5, 80, 30])];
                thing(UIA_ListItemControlTypeId, "", [40, top, 900, 40], inside)
            };
            let own = [60, 200, 90, 32];
            let herself = thing(UIA_GroupControlTypeId, "", [40, 100, 900, 160], vec![text("Karin Ek", [60, 110, 64, 28]), text("Säljare i Luleå", [60, 146, 120, 18]), button("Redigera", own)]);
            let rows = ["Anna Lind", "Bo Strand", "Karin Ek (du)", "Omar Haddad", "Petra Sund"].iter().enumerate().map(row);
            let hers = [640, 425, 80, 30];
            Scene {
                windows: one(BROWSER, vec![page([herself].into_iter().chain(rows).collect())]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Redigera", "Karin Ek", (680, 440), hers) },
                    Want { at_once: false, ..finds_beside("Redigera", "Karin Ek", (732, 442), hers) },
                    Want { exact: true, ..finds_beside("Redigera", "Karin Ek", (680, 440), hers) },
                    finds_beside("Redigera", "Karin Ek", (105, 216), own),
                ],
            }
        }
        // Her name is in a list, too, where nothing can be done. And the text on her card is level
        // with the button for somebody else.
        "a_longer_name_on_a_card" => {
            let menu = ["Karin Ek", "Omar Haddad", "Bo Strand"].iter().enumerate().map(|(i, name)| thing(UIA_ListItemControlTypeId, "", [20, 155 + 40 * i as i32, 180, 36], vec![text(name, [30, 163 + 40 * i as i32, 90, 18])]));
            let card = |(i, name): (usize, &&str)| {
                let left = 220 + 270 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [left, 110, 260, 190], vec![text(name, [left + 12, 120, 8 * name.len() as i32, 20]), button("Fler alternativ", [left + 12, 260, 90, 30])])
            };
            let panel = thing(UIA_GroupControlTypeId, "", [780, 100, 200, 300], vec![text("Bo Strand", [790, 116, 72, 22]), button("Fler alternativ", [940, 114, 32, 32])]);
            let hers = [232, 260, 90, 30];
            Scene {
                windows: one(BROWSER, vec![page(menu.chain(["Karin Ek, uppdaterad i dag", "Omar Haddad"].iter().enumerate().map(card)).chain([panel]).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("Fler alternativ", "Karin Ek", (277, 275), hers),
                    Want { exact: true, ..finds_beside("Fler alternativ", "Karin Ek", (277, 275), hers) },
                    // A little beside it.
                    finds_beside("Fler alternativ", "Karin Ek", (326, 275), hers),
                    finds_beside("Fler alternativ", "Omar Haddad", (547, 275), [502, 260, 90, 30]),
                    finds_beside("Fler alternativ", "Bo Strand", (956, 130), [940, 114, 32, 32]),
                ],
            }
        }
        // The bins are called what the files are, and one of those is a part of the others.
        "budgets" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 200 + 40 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [200, top, 700, 40], vec![text(name, [220, top + 10, 120, 20]), button(&format!("Ta bort {name}"), [800, top + 5, 30, 30])])
            };
            let bin = |n: i32| [800, 205 + 40 * n, 30, 30];
            Scene {
                windows: one(BROWSER, vec![page(["Budget 2026", "Budget", "Budget 2027"].iter().enumerate().map(row).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("trash can", "Budget", (815, 260), bin(1)),
                    // One row off, both ways.
                    Want { at_once: false, ..finds_beside("trash can", "Budget", (815, 300), bin(1)) },
                    Want { at_once: false, ..finds_beside("Ta bort", "Budget", (815, 220), bin(1)) },
                    finds_beside("trash can", "Budget 2027", (815, 260), bin(2)),
                    finds_beside("Ta bort", "Budget 2026", (815, 260), bin(0)),
                ],
            }
        }
        // A question that comes up below the button on her row, and has one with the same name.
        "are_you_sure" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 200 + 40 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [20, top, 900, 40], vec![text(name, [40, top + 11, 8 * name.len() as i32, 18]), button("Ta bort", [810, top + 5, 80, 30])])
            };
            let yes = [800, 372, 80, 30];
            let question = thing(UIA_GroupControlTypeId, "", [620, 316, 280, 100], vec![text("Ta bort Karin Ek?", [636, 328, 136, 20]), button("Avbryt", [700, 372, 80, 30]), button("Ta bort", yes)]);
            Scene {
                windows: one(BROWSER, vec![page(["Anna Lind", "Bo Strand", "Karin Ek", "Omar Haddad", "Petra Sund", "Sven Ås"].iter().enumerate().map(row).chain([question]).collect())]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("Ta bort", "Karin Ek", (840, 387), yes) },
                    Want { exact: true, ..finds_beside("Ta bort", "Karin Ek", (840, 387), yes) },
                    finds_beside("Ta bort", "Ta bort Karin Ek?", (840, 387), yes),
                    finds_beside("Ta bort", "Karin Ek", (850, 300), [810, 285, 80, 30]),
                ],
            }
        }
        // The tab in the browser is called what the chat on the page is about.
        "chat_on_a_page" => {
            let tab = |name: &str, left: i32| thing(UIA_TabItemControlTypeId, name, [left, 0, 240, 36], vec![button("Stäng", [left + 212, 8, 20, 20])]);
            let cross = [364, 97, 26, 26];
            let chat = thing(UIA_GroupControlTypeId, "", [100, 90, 300, 400], vec![text("Karin Ek (extern)", [110, 100, 136, 20]), button("Stäng", cross), text("Hej! Hur går det?", [110, 160, 140, 18])]);
            Scene {
                windows: one(BROWSER, [vec![tab("Karin Ek", 10), tab("Nyheter", 250)], corner(1000, 0), vec![page(vec![chat])]].concat()),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds_beside("X", "Karin Ek", (377, 110), cross) },
                    Want { exact: true, ..finds_beside("X", "Karin Ek", (377, 110), cross) },
                    finds_beside("X", "Karin Ek", (232, 18), [222, 8, 20, 20]),
                ],
            }
        }
        // A picture of each person comes first on the row, and is called what the person is.
        "people_with_pictures" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 200 + 40 * i as i32;
                let inside = vec![thing(UIA_ImageControlTypeId, name, [40, top + 4, 32, 32], vec![]), text(name, [84, top + 11, 90, 18]), button("Redigera", [610, top + 5, 80, 30])];
                thing(UIA_ListItemControlTypeId, "", [20, top, 900, 40], inside)
            };
            let edit = |n: i32| [610, 205 + 40 * n, 80, 30];
            Scene {
                windows: one(BROWSER, vec![page(["Anna Lind", "Bo Strand", "Karin Ek", "Omar Haddad", "Petra Sund"].iter().enumerate().map(row).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("Redigera", "Karin Ek", (650, 300), edit(2)),
                    // One row off, both ways, and two.
                    finds_beside("Redigera", "Karin Ek", (650, 340), edit(2)),
                    finds_beside("Redigera", "Karin Ek", (650, 260), edit(2)),
                    finds_beside("Redigera", "Karin Ek", (650, 380), edit(2)),
                    Want { exact: true, ..finds_beside("Redigera", "Karin Ek", (650, 340), edit(2)) },
                ],
            }
        }
        // Answers lie inside the comment that they are for, and a file inside its folder.
        "answers" => {
            let comment = |name: &str, left: i32, top: i32, high: i32, answers: Vec<Thing>| {
                let own = vec![text(name, [left + 10, top + 3, 90, 18]), text("Bra skrivet, tack!", [left + 10, top + 30, 140, 18]), button("Svara", [left + 10, top + 54, 50, 20])];
                thing(UIA_ListItemControlTypeId, "", [left, top, 640, high], [own, answers].concat())
            };
            let dots = |top: i32| button("Fler alternativ", [970, top + 3, 24, 24]);
            let file = |name: &str, left: i32, top: i32| thing(UIA_TreeItemControlTypeId, name, [left, top, 996 - left, 30], vec![text(name, [left + 20, top + 6, 70, 18]), dots(top)]);
            let folder = thing(UIA_TreeItemControlTypeId, "Ekonomi", [760, 200, 236, 120], vec![text("Ekonomi", [780, 206, 60, 18]), dots(200), file("Avtal", 780, 230), file("Fakturor", 780, 260), file("Kvitton", 780, 290)]);
            let (hers, his) = ([110, 204, 50, 20], [150, 289, 50, 20]);
            Scene {
                windows: one(BROWSER, vec![page(vec![
                    comment("Karin Ek", 100, 150, 260, vec![comment("Omar Haddad", 140, 235, 80, vec![]), comment("Petra Sund", 140, 320, 80, vec![])]),
                    comment("Bo Strand", 100, 420, 80, vec![]),
                    folder,
                    file("Personal", 760, 320),
                ])]),
                written: vec![],
                wants: vec![
                    finds_beside("Svara", "Karin Ek", (135, 214), hers),
                    finds_beside("Svara", "Omar Haddad", (175, 299), his),
                    // It points right at the answer below, or at the file below.
                    Want { at_once: false, ..finds_beside("Svara", "Karin Ek", (175, 299), hers) },
                    Want { at_once: false, ..finds_beside("Fler alternativ", "Ekonomi", (982, 245), [970, 203, 24, 24]) },
                    finds_beside("Fler alternativ", "Ekonomi", (982, 215), [970, 203, 24, 24]),
                    finds_beside("Fler alternativ", "Avtal", (982, 245), [970, 233, 24, 24]),
                ],
            }
        }
        // A heart that is called something of its own, or nothing, beside a button that says
        // “Spara”. On another picture the heart itself is called that.
        "heart_and_save" => {
            let (one_heart, another, saves) = ([400, 200, 36, 36], [400, 400, 36, 36], [860, 560, 32, 32]);
            Scene {
                windows: one(BROWSER, vec![page(vec![
                    button("Lägg till i önskelistan", one_heart), button("Spara", [452, 200, 70, 36]),
                    button("", another), button("Spara", [452, 400, 70, 36]),
                    button("Spara", saves),
                ])]),
                written: vec![],
                wants: vec![
                    Want { at_once: false, ..finds("heart icon", (418, 218), one_heart) },
                    Want { at_once: false, ..finds("heart icon", (390, 218), one_heart) },
                    Want { at_once: false, ..finds("hjärtat", (418, 418), another) },
                    Want { at_once: false, ..finds("hjärtat", (418, 442), another) },
                    Want { exact: true, ..finds("hjärtat", (418, 418), another) },
                    finds("heart icon", (876, 576), saves),
                    finds("hjärtat", (902, 578), saves),
                ],
            }
        }
        // Words that can only be read, and a button that is called something like them.
        "written_words" => Scene {
            windows: one(BROWSER, vec![page(vec![button("Välj datum", [300, 200, 100, 32]), button("Filtrera", [300, 400, 90, 32])])]),
            written: vec![written("Kalender", 120, 208), written("Välj datum", 310, 208), written("Filter", 120, 408), written("Filtrera", 310, 408)],
            wants: vec![finds("Kalender", (150, 215), [120, 208, 64, 14]), finds("Filter", (140, 415), [120, 408, 48, 14]), finds("funnel icon", (400, 415), [300, 400, 90, 32])],
        },
        // Bills in an app that is busy, and a button for all of them.
        // What belongs to a name isn't always level with it.
        "a_bin_below_the_dots" | "a_bin_below_the_dots_in_a_list" => {
            let people = ["Karin Ek", "Omar Haddad", "Li Berg", "Sara Lund"];
            let (dots, bin) = (|row: i32| [860, 100 + 80 * row, 32, 32], |row: i32| [860, 138 + 80 * row, 32, 32]);
            let row = |(i, who): (usize, &&str)| {
                let i = i as i32;
                let inside = vec![text(who, [36, 106 + 80 * i, 90, 20]), button("", dots(i)), button("", bin(i)), text("12 december", [36, 144 + 80 * i, 90, 20])];
                if name == "a_bin_below_the_dots" { inside } else { vec![thing(UIA_ListItemControlTypeId, "", [24, 96 + 80 * i, 900, 80], inside)] }
            };
            Scene {
                windows: one(BROWSER, vec![page(people.iter().enumerate().flat_map(row).collect())]),
                written: vec![],
                wants: vec![
                    never_beside_that("papperskorg", "Omar Haddad", (876, 234), bin(1)),
                    closely(finds_beside("papperskorg", "Omar Haddad", (876, 234), bin(1))),
                    finds_beside("tre prickar", "Omar Haddad", (876, 196), dots(1)),
                ],
            }
        }
        "dots_and_a_heart_on_a_card" => {
            let (dots, heart) = (|n: i32| [280 + 320 * n, 108, 40, 40], |n: i32| [280 + 320 * n, 272, 40, 40]);
            let card = |(i, title): (usize, &&str)| {
                let (n, left) = (i as i32, 40 + 320 * i as i32);
                let inside = vec![text(title, [left + 16, 118, 80, 20]), button("", dots(n)), text("1 200 kr", [left + 16, 282, 70, 20]), button("", heart(n))];
                thing(UIA_ListItemControlTypeId, "", [left, 100, 290, 220], inside)
            };
            Scene {
                windows: one(BROWSER, vec![page(["Soffa", "Skrivbord", "Bokhylla"].iter().enumerate().map(card).collect())]),
                written: vec![],
                wants: vec![
                    never_beside_that("hjärtat", "Skrivbord", (620, 292), heart(1)),
                    closely(finds_beside("hjärtat", "Skrivbord", (620, 292), heart(1))),
                ],
            }
        }
        // “1 vald”, and a bin for the file that is chosen in the list below.
        "a_bar_above_the_list" => {
            let bin = [862, 130, 40, 40];
            let row = |(i, file): (usize, &&str)| {
                let top = 192 + 55 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [24, top, 900, 55], vec![text(file, [36, top + 17, 90, 20]), button("", [862, top + 7, 40, 40])])
            };
            let bar = [text("1 vald", [36, 140, 60, 20]), button("", [816, 130, 40, 40]), button("", bin)];
            let rows = ["Budget 2025", "Budget 2026", "Budget 2027", "Semesterlista", "Protokoll", "Avtal"].iter().enumerate().map(row);
            Scene {
                windows: one(BROWSER, vec![page(bar.into_iter().chain(rows).collect())]),
                written: vec![],
                wants: ["Budget 2025", "Protokoll"].into_iter().flat_map(|file| [
                    never_beside_that("papperskorg", file, (882, 150), bin),
                    closely(finds_beside("papperskorg", file, (882, 150), bin)),
                ]).collect(),
            }
        }
        "only_the_first_has_her_name" => {
            let orders = [("Karin Ek", "Order 1001"), ("", "Order 1002"), ("", "Order 1003"), ("Omar Haddad", "Order 1004")];
            let bin = |row: i32| [782, 107 + 50 * row, 36, 36];
            let row = |(i, (who, order)): (usize, &(&str, &str))| {
                let top = 100 + 50 * i as i32;
                let cell = |name: &str, left: i32, width: i32, inside: Vec<Thing>| thing(UIA_DataItemControlTypeId, name, [left, top, width, 50], inside);
                let its = if who.is_empty() { vec![] } else { vec![text(who, [36, top + 15, 90, 20])] };
                let cells = vec![cell(who, 24, 200, its), cell(order, 224, 400, vec![text(order, [236, top + 15, 90, 20])]), cell("", 624, 300, vec![button("", bin(i as i32))])];
                thing(UIA_DataItemControlTypeId, "", [24, top, 900, 50], cells)
            };
            Scene {
                windows: one(BROWSER, vec![page(orders.iter().enumerate().map(row).collect())]),
                written: vec![],
                wants: vec![
                    never_beside_that("papperskorg", "Karin Ek", (800, 175), bin(1)),
                    closely(finds_beside("papperskorg", "Karin Ek", (800, 175), bin(1))),
                    closely(finds_beside("papperskorg", "Karin Ek", (800, 225), bin(2))),
                ],
            }
        }
        "her_and_her_too" => {
            let bin = |row: i32| [782, 107 + 50 * row, 36, 36];
            let row = |(i, who): (usize, &&str)| {
                let top = 100 + 50 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [24, top, 900, 50], vec![text(who, [36, top + 15, 90, 20]), button("", bin(i as i32))])
            };
            Scene {
                windows: one(BROWSER, vec![page(["Karin Ek", "Li Berg", "Karin Ek (du)", "Omar Haddad"].iter().enumerate().map(row).collect())]),
                written: vec![],
                wants: vec![
                    never_beside_that("papperskorg", "Karin Ek", (800, 225), bin(2)),
                    closely(finds_beside("papperskorg", "Karin Ek", (800, 225), bin(2))),
                ],
            }
        }
        // A sign is a name, and it says that this is another one.
        "plus_and_minus" => {
            let (minus, plus) = (|row: i32| [700, 109 + 50 * row, 32, 32], |row: i32| [764, 109 + 50 * row, 32, 32]);
            let row = |(i, what): (usize, &&str)| {
                let (i, top) = (i as i32, 100 + 50 * i as i32);
                let inside = vec![text(what, [36, top + 15, 90, 20]), button("−", minus(i)), text("2", [742, top + 15, 12, 20]), button("+", plus(i))];
                thing(UIA_ListItemControlTypeId, "", [24, top, 900, 50], inside)
            };
            Scene {
                windows: one(BROWSER, vec![page(["Kaffe", "Te", "Mjölk"].iter().enumerate().map(row).collect())]),
                written: vec![],
                wants: vec![never_beside_that("plus", "Te", (716, 175), plus(1)), never_beside_that("öka antalet", "Te", (716, 175), plus(1))],
            }
        }
        // Nobody tells what is drawn on the rows, but anyone can read it.
        "words_on_the_rows" => {
            let files = ["Budget", "Semester", "Protokoll", "Bilder"];
            let install = |row: i32| [760, 107 + 50 * row, 120, 36];
            let row = |(i, what): (usize, &&str)| thing(UIA_ListItemControlTypeId, what, [24, 100 + 50 * i as i32, 900, 50], vec![thing(UIA_ImageControlTypeId, "", install(i as i32), vec![])]);
            let on_them = |(i, what): (usize, &&'static str)| [written(what, 36, 118 + 50 * i as i32), written("Installera", 780, 118 + 50 * i as i32)];
            Scene {
                windows: one("SomeWindow", vec![thing(UIA_ListControlTypeId, "", [24, 100, 900, 300], files.iter().enumerate().map(row).collect())]),
                written: files.iter().enumerate().flat_map(on_them).collect(),
                wants: vec![
                    finds_beside("Installera", "Protokoll", (820, 175), install(2)),
                    closely(finds_beside("Installera", "Protokoll", (820, 225), install(2))),
                    closely(never_beside_that("Installera", "Protokoll", (820, 175), install(2))),
                ],
            }
        }
        // The same names are in a menu beside the list, where the rows are lower.
        "a_menu_beside_pictures" => {
            let files = ["Avtal", "Budget", "Protokoll", "Semester"];
            let in_the_menu = |(i, what): (usize, &&str)| thing(UIA_ListItemControlTypeId, what, [0, 100 + 36 * i as i32, 200, 36], vec![text(what, [20, 108 + 36 * i as i32, 80, 20])]);
            let picture = |row: i32| [880, 155 + 50 * row, 40, 40];
            let row = |(i, what): (usize, &&str)| {
                let top = 150 + 50 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [240, top, 740, 50], vec![text(what, [260, top + 15, 80, 20]), thing(UIA_ImageControlTypeId, "", picture(i as i32), vec![])])
            };
            let both = files.iter().enumerate().map(in_the_menu).chain(files.iter().enumerate().map(row));
            Scene {
                windows: one(BROWSER, vec![page(both.collect())]),
                written: vec![],
                wants: vec![never_beside_that("papperskorg", "Protokoll", (900, 225), picture(2)), closely(finds_beside("papperskorg", "Protokoll", (900, 275), picture(2)))],
            }
        }
        // Three dots beside the name on each card, on a page that doesn't tell where a card ends.
        "dots_on_flat_cards" | "dots_on_cards" => {
            let dots = |n: i32| [201 + 225 * n, 198, 20, 20];
            let card = |(i, who): (usize, &&str)| {
                let left = 20 + 225 * i as i32;
                let inside = vec![text(who, [left + 10, 202, 99, 18]), button("", dots(i as i32)), text("1 200 kr", [left + 10, 390, 70, 18])];
                if name == "dots_on_cards" { vec![thing(UIA_ListItemControlTypeId, "", [left, 190, 209, 228], inside)] } else { inside }
            };
            let right = |n: i32| finds_beside("tre prickar", "Budget 2027", (211 + 225 * n, 208), dots(3));
            Scene {
                windows: one(BROWSER, vec![page(["Faktura 1024", "Anna Lind", "Sara Lund", "Budget 2027"].iter().enumerate().flat_map(card).collect())]),
                written: vec![],
                wants: vec![
                    Want { at_once: name == "dots_on_cards", ..right(3) }, closely(right(3)), Want { at_once: false, ..right(1) }, Want { at_once: false, ..right(2) },
                    // The dots right before her name are somebody else's.
                    never_beside_that("tre prickar", "Anna Lind", (211, 208), dots(1)),
                ],
            }
        }
        // A bar with words above a list with pictures. “Ta bort” there is for all that are chosen.
        "words_above_the_list" => {
            let bin = |row: i32| [862, 178 + 45 * row, 40, 40];
            let row = |(i, file): (usize, &&str)| {
                let i = i as i32;
                thing(UIA_ListItemControlTypeId, "", [24, 176 + 45 * i, 900, 45], vec![text(file, [60, 188 + 45 * i, 90, 20]), button("", bin(i))])
            };
            let bar = [text("1 vald", [36, 140, 60, 20]), button("Ta bort", [830, 132, 72, 36])];
            Scene {
                windows: one(BROWSER, vec![page(bar.into_iter().chain(["Budget 2025", "Budget 2026", "Budget 2027", "Avtal"].iter().enumerate().map(row)).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("papperskorg", "Budget 2025", (882, 198), bin(0)), closely(finds_beside("papperskorg", "Budget 2025", (882, 198), bin(0))),
                    finds_beside("papperskorg", "Budget 2026", (882, 243), bin(1)), finds_beside("Ta bort", "Budget 2027", (882, 288), bin(2)),
                    // Nobody said which row, so it has to look. Then it's what it points at.
                    never_beside_that("papperskorg", "", (882, 198), bin(0)), closely(finds("papperskorg", (882, 198), bin(0))),
                ],
            }
        }
        "a_column_called_favourites" => {
            let star = |row: i32| [510, 172 + 50 * row, 40, 40];
            let row = |(i, file): (usize, &&str)| {
                let i = i as i32;
                thing(UIA_DataItemControlTypeId, "", [24, 168 + 50 * i, 900, 50], vec![text(file, [36, 183 + 50 * i, 90, 20]), button("", star(i))])
            };
            let head = thing(UIA_HeaderItemControlTypeId, "Favorit", [500, 118, 100, 50], vec![text("Favorit", [510, 133, 50, 20])]);
            Scene {
                windows: one(BROWSER, vec![page([head].into_iter().chain(["Budget 2025", "Budget 2026", "Budget 2027", "Avtal"].iter().enumerate().map(row)).collect())]),
                written: vec![],
                wants: vec![finds_beside("stjärnan", "Budget 2026", (530, 242), star(1)), finds_beside("stjärnan", "Budget 2027", (530, 292), star(2))],
            }
        }
        // “Inställningar” in the menu is level with his row, and so is “Papperskorg” with hers.
        "a_menu_that_is_level_with_the_rows" | "a_menu_that_is_level_with_flat_rows" => {
            let (gear, bin) = (|row: i32| [836, 199 + 55 * row, 40, 40], |row: i32| [882, 199 + 55 * row, 40, 40]);
            let row = |(i, who): (usize, &&str)| {
                let i = i as i32;
                let inside = vec![text(who, [236, 209 + 55 * i, 90, 20]), button("", gear(i)), button("", bin(i))];
                if name == "a_menu_that_is_level_with_flat_rows" { inside } else { vec![thing(UIA_DataItemControlTypeId, "", [224, 192 + 55 * i, 750, 55], inside)] }
            };
            let menu = ["Översikt", "Inställningar", "Användare", "Papperskorg"].iter().enumerate().map(|(i, name)| thing(UIA_HyperlinkControlTypeId, name, [16, 201 + 55 * i as i32, 160, 36], vec![]));
            let (his, hers) = (finds_beside("kugghjul", "Omar Haddad", (856, 274), gear(1)), finds_beside("papperskorg", "Sara Lund", (902, 384), bin(3)));
            Scene {
                windows: one(BROWSER, vec![page(menu.chain(["Karin Ek", "Omar Haddad", "Li Berg", "Sara Lund"].iter().enumerate().flat_map(row)).collect())]),
                written: vec![],
                wants: vec![closely(finds_beside("kugghjul", "Omar Haddad", (856, 274), gear(1))), closely(finds_beside("papperskorg", "Sara Lund", (902, 384), bin(3))), his, hers],
            }
        }
        // The name and the address of each of them, with a bin and a pen, as high as each other.
        "two_even_lines" | "two_even_lines_with_words" => {
            let picture = |who: i32, line: i32| [860, 100 + 80 * who + 40 * line, 40, 40];
            let called = if name == "two_even_lines" { ["\u{e74d}", "\u{e70f}"] } else { ["Skicka sms", "Ta bort kunden"] };
            let lines = |(who, person): (usize, &&str)| {
                let line = |(line, words): (usize, &str)| [text(words, [36, 110 + 80 * who as i32 + 40 * line as i32, 90, 20]), button(called[line], picture(who as i32, line as i32))];
                [*person, "Storgatan 12"].into_iter().enumerate().flat_map(line).collect::<Vec<_>>()
            };
            let words = if name == "two_even_lines" { "pennan" } else { "Radera" };
            Scene {
                windows: one(BROWSER, vec![page(["Karin Ek", "Omar Haddad", "Li Berg", "Sara Lund"].iter().enumerate().flat_map(lines).collect())]),
                written: vec![],
                wants: vec![never_beside_that(words, "Omar Haddad", (880, 240), picture(1, 1)), closely(finds_beside(words, "Omar Haddad", (880, 240), picture(1, 1)))],
            }
        }
        // “Karin Ek” in the first list, and “Karin Ek (vikarie)” in the one beside it.
        "two_lists_beside_each_other" => {
            let bin = |list: i32, row: i32| [390 + 480 * list, 104 + 42 * row, 32, 32];
            let row = |list: i32| move |(i, who): (usize, &&str)| {
                let (i, left) = (i as i32, 20 + 480 * list);
                [text(who, [left + 10, 110 + 42 * i, 130, 20]), button("", [bin(list, i)[0] - 36, bin(list, i)[1], 32, 32]), button("", bin(list, i))]
            };
            let lists = [["Karin Ek", "Omar Haddad", "Li Berg", "Sara Lund"], ["Bo Strand", "Vera Holm", "Karin Ek (vikarie)", "Petra Sund"]];
            let all = lists.iter().enumerate().flat_map(|(list, those)| those.iter().enumerate().flat_map(row(list as i32)));
            Scene {
                windows: one(BROWSER, vec![page(all.collect())]),
                written: vec![],
                wants: vec![
                    never_beside_that("papperskorg", "Karin Ek", (886, 204), bin(1, 2)), closely(finds_beside("papperskorg", "Karin Ek", (886, 204), bin(1, 2))),
                    // A row off, in the other list.
                    never_beside_that("papperskorg", "Karin Ek", (886, 162), bin(1, 2)), never_beside_that("papperskorg", "Karin Ek", (886, 246), bin(1, 2)),
                ],
            }
        }
        // “Karin Ek” is in the list of chats, too, and there she's level with somebody else's mail.
        "chats_beside_mails" => {
            let chats = ["Sara Lund", "Karin Ek", "Bo Strand", "Li Berg"].iter().enumerate().map(|(i, who)| thing(UIA_HyperlinkControlTypeId, who, [20, 300 + 28 * i as i32, 70, 20], vec![]));
            let star = |row: i32| [900, 100 + 50 * row, 40, 40];
            let mail = |(i, who): (usize, &&str)| {
                let i = i as i32;
                thing(UIA_DataItemControlTypeId, "", [240, 95 + 50 * i, 720, 50], vec![text(who, [300, 110 + 50 * i, 8 * who.len() as i32, 20]), button("", star(i))])
            };
            let mails = ["Omar Haddad", "Vera Holm", "Karin, jag 3", "Petra Sund", "Åsa Vik", "Bo Ek", "Karin Ek, jag (3)", "Anna Lind"];
            Scene {
                windows: one(BROWSER, vec![page(chats.chain(mails.iter().enumerate().map(mail)).collect())]),
                written: vec![],
                wants: [(220, 2), (370, 6), (270, 3), (320, 4)].map(|(y, row)| Want { at_once: false, ..finds_beside("stjärnan", "Karin Ek", (920, y), star(row)) }).into(),
            }
        }
        // It gives no place for what has just been scrolled to. A folder has that name, but isn't on that row.
        "a_folder_called_the_bin" => {
            let row = |(i, file): (usize, &&str)| {
                let i = i as i32;
                thing(UIA_ListItemControlTypeId, "", [240, 192 + 55 * i, 700, 55], vec![text(file, [260, 209 + 55 * i, 90, 20]), button("", [882, 199 + 55 * i, 40, 40])])
            };
            let folder = thing(UIA_HyperlinkControlTypeId, "Papperskorg", [16, 600, 160, 36], vec![]);
            Scene {
                windows: one(BROWSER, vec![page([folder].into_iter().chain(["Budget 2026", "Protokoll", "Avtal"].iter().enumerate().map(row)).collect())]),
                written: vec![],
                wants: vec![
                    Want { at: None, ..never_beside_that("papperskorg", "Protokoll", (0, 0), [882, 254, 40, 40]) },
                    Want { at: None, ..finds("papperskorg", (0, 0), [16, 600, 160, 36]) },
                ],
            }
        }
        // Two rows are Sara's, and only the first one is called that. What it has in the same place as the end of that row is only its own button.
        "a_row_without_a_name" => {
            let edit = |row: i32| [900, 209 + 78 * row, 40, 40];
            let row = |(i, who): (usize, &&str)| {
                let top = 190 + 78 * i as i32;
                let words = if who.is_empty() { vec![] } else { vec![text(who, [32, top + 30, 81, 18])] };
                thing(UIA_DataItemControlTypeId, who, [20, top, 920, 78], words.into_iter().chain([button("Redigera", edit(i as i32))]).collect())
            };
            Scene {
                windows: one(BROWSER, vec![page(["Budget 2026", "Sara Lund", "", "Avtal"].iter().enumerate().map(row).collect())]),
                written: vec![],
                wants: vec![never_beside_that("Redigera", "Sara Lund", (920, 385), edit(2)), closely(finds_beside("Redigera", "Sara Lund", (920, 385), edit(2)))],
            }
        }
        // The same button on each card, on a page that doesn't tell where a card ends.
        "words_on_flat_cards" => {
            let edit = |n: i32| [150 + 225 * n, 198, 70, 24];
            let card = |(i, who): (usize, &&str)| [text(who, [30 + 225 * i as i32, 202, 99, 18]), button("Redigera", edit(i as i32))];
            let right = |n: i32| finds_beside("Redigera", "Budget 2027", (185 + 225 * n, 210), edit(3));
            Scene {
                windows: one(BROWSER, vec![page(["Faktura 1024", "Anna Lind", "Sara Lund", "Budget 2027"].iter().enumerate().flat_map(card).collect())]),
                written: vec![],
                wants: vec![right(3), closely(right(3)), Want { at_once: false, ..right(1) }, Want { at_once: false, ..right(2) }, Want { at_once: false, ..finds_beside("Redigera", "Anna Lind", (185, 210), edit(1)) }],
            }
        }
        // The app doesn't tell what is written on a button, but anyone can read it.
        "a_word_drawn_on_a_button" => {
            let button = button("", [500, 300, 120, 32]);
            Scene {
                windows: one(BROWSER, vec![page(vec![text(GUESSES, [20, 600, 40, 20]), button])]),
                written: vec![written("Skicka", 535, 309)],
                wants: vec![finds("Skicka", (480, 316), [500, 300, 120, 32]), finds("Skicka", (560, 316), [500, 300, 120, 32])],
            }
        }
        // A heart in the lower corner of each card, right beside the name on the next one.
        "hearts_between_flat_cards" => {
            let heart = |n: i32| [426 + 450 * n, 390, 20, 20];
            let card = |(i, what): (usize, &&str)| [text(what, [480 - 450 + 450 * i as i32, 366, 45, 18]), button("", heart(i as i32))];
            Scene {
                windows: one(BROWSER, vec![page(["Offert", "Avtal"].iter().enumerate().flat_map(card).collect())]),
                written: vec![],
                wants: vec![never_beside_that("hjärtat", "Avtal", (436, 400), heart(1)), never_beside_that("hjärtat", "Avtal", (886, 400), heart(1)), closely(finds_beside("hjärtat", "Avtal", (886, 400), heart(1)))],
            }
        }
        // One picture before the name, and one after it.
        "a_star_and_a_bin" | "a_star_and_a_bin_on_flat_rows" => {
            let (star, bin) = (|row: i32| [30, 196 + 50 * row, 32, 32], |row: i32| [880, 196 + 50 * row, 32, 32]);
            let row = |(i, who): (usize, &&str)| {
                let i = i as i32;
                let inside = vec![button("", star(i)), text(who, [80, 203 + 50 * i, 90, 18]), text("12 december", [600, 203 + 50 * i, 90, 18]), button("", bin(i))];
                if name == "a_star_and_a_bin" { vec![thing(UIA_ListItemControlTypeId, "", [20, 187 + 50 * i, 920, 50], inside)] } else { inside }
            };
            let at_once = name == "a_star_and_a_bin";
            Scene {
                windows: one(BROWSER, vec![page(["Karin Ek", "Li Berg", "Omar Haddad"].iter().enumerate().flat_map(row).collect())]),
                written: vec![],
                wants: vec![
                    Want { at_once, ..finds_beside("stjärnan", "Li Berg", (46, 262), star(1)) }, closely(finds_beside("stjärnan", "Li Berg", (46, 262), star(1))),
                    Want { at_once, ..finds_beside("papperskorg", "Li Berg", (896, 262), bin(1)) }, closely(finds_beside("papperskorg", "Li Berg", (896, 262), bin(1))),
                ],
            }
        }
        // The names are in a menu beside the list as well, in another order. There, “Faktura 1025” is level with the first row.
        "a_menu_in_another_order" | "a_menu_beside_flat_rows" => {
            let picture = |row: i32, column: i32| [900 - 36 * column, 193 + 39 * row, 32, 32];
            let row = |(i, who): (usize, &&str)| {
                let i = i as i32;
                let inside = vec![text(who, [252, 200 + 39 * i, 108, 18]), button("", picture(i, 1)), button("", picture(i, 0))];
                if name == "a_menu_beside_flat_rows" { inside } else { vec![thing(UIA_ListItemControlTypeId, "", [240, 190 + 39 * i, 700, 39], inside)] }
            };
            let in_the_menu = |(i, who): (usize, &&str)| thing(UIA_ListItemControlTypeId, who, [0, 190 + 34 * i as i32, 200, 34], vec![text(who, [16, 198 + 34 * i as i32, 108, 18])]);
            let rows = ["Elbolaget", "Faktura 1025", "Kommunen"].iter().enumerate().flat_map(row);
            let right = |row: i32| finds_beside("papperskorg", "Faktura 1025", (916, 209 + 39 * row), picture(1, 0));
            Scene {
                windows: one(BROWSER, vec![page(rows.chain(["Faktura 1025", "Kommunen", "Elbolaget"].iter().enumerate().map(in_the_menu)).collect())]),
                written: vec![],
                wants: vec![Want { at_once: false, ..right(1) }, closely(right(1)), Want { at_once: false, ..right(0) }],
            }
        }
        // The same as “busy”, with a picture on each row.
        "busy_pictures" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 200 + 40 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [20, top, 900, 40], vec![text(name, [40, top + 11, 90, 18]), button("", [610, top + 5, 30, 30])])
            };
            let rows = ["Elbolaget", "Hyresvärden", "Kommunen", "Vattenverket", "Telebolaget"].iter().enumerate().map(row);
            Scene {
                windows: one(BROWSER, vec![page(rows.chain([text(BUSY, [20, 600, 40, 20])]).collect())]),
                written: vec![],
                wants: vec![
                    never_beside_that("papperskorg", "Kommunen", (625, 300), [610, 285, 30, 30]),
                    closely(finds_beside("papperskorg", "Kommunen", (625, 300), [610, 285, 30, 30])),
                    never_beside_that("papperskorg", "Kommunen", (625, 340), [610, 285, 30, 30]),
                ],
            }
        }
        "busy" => {
            let row = |(i, name): (usize, &&str)| {
                let top = 200 + 40 * i as i32;
                thing(UIA_ListItemControlTypeId, "", [20, top, 900, 40], vec![text(name, [40, top + 11, 90, 18]), button("Betala", [610, top + 5, 80, 30])])
            };
            let pay = |n: i32| [610, 205 + 40 * n, 80, 30];
            let rows = ["Elbolaget", "Hyresvärden", "Kommunen", "Elbolaget", "Telebolaget"].iter().enumerate().map(row);
            Scene {
                windows: one(BROWSER, vec![page(rows.chain([button("Betala alla", [800, 100, 110, 32]), text(BUSY, [20, 600, 40, 20])]).collect())]),
                written: vec![],
                wants: vec![
                    finds_beside("Betala", "Kommunen", (650, 300), pay(2)),
                    // One row off, and there are two from the same company.
                    Want { at_once: false, ..finds_beside("Betala", "Elbolaget", (650, 260), pay(0)) },
                    Want { exact: true, at_once: false, ..finds_beside("Betala", "Elbolaget", (650, 260), pay(1)) },
                ],
            }
        }
        other => panic!("{other}"),
    }
}

/// So many processes share the scenes, since each search takes a while.
const PARTS: usize = 4;

/// Run by itself on its own desktop. Writes what was found to a file.
#[test]
#[ignore = "the other tests start it on a desktop that is never shown"]
fn on_a_hidden_desktop() {
    let Ok(out) = std::env::var("GLIDE_MADE_UP_TREES") else { return };
    let part: usize = std::env::var("GLIDE_MADE_UP_PART").unwrap().parse().unwrap();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let uia: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }.unwrap();
    if let Ok(patient) = uia.cast::<IUIAutomation2>() {
        let _ = unsafe { patient.SetTransactionTimeout(900) };
    }
    let finder = Finder::new(uia);
    let mut all = HashMap::new();
    for name in SCENES.into_iter().skip(part).step_by(PARTS) {
        let Scene { windows, written, wants } = scene(name);
        *WRITTEN.lock().unwrap() = Some(written);
        let up = put_up(windows);
        // Something else may be in front, as Glide's own bar.
        IN_FRONT.store(if name == "the_only_one" { 0 } else { *up.last().unwrap() }, Ordering::SeqCst);
        let found = wants.iter().map(|want| {
            let (x, y) = want.at.unwrap_or_default();
            // On a screen that is 1920 pixels wide.
            let reach = if want.exact { 58.0 } else { 288.0 };
            let wanted = Wanted {
                find: want.words.into(), beside: want.beside.into(), x, y, reach, scale: 1.0,
                anywhere: want.at.is_none(), exact: want.exact, drag: want.drag, elsewhere: None,
                seen: want.seen, list: want.list, scroll: want.scroll, only_read: want.only_read, alone: want.alone,
                // Another window lies in front then, as Glide's own bar may.
                window: if name == "the_only_one" { *up.last().unwrap() } else { 0 },
            };
            // A search only gets so much time. When it's the PC that has too much to do, and not
            // the made-up app, it's done again. What has been scrolled to can be seen after that.
            let is_slow = [SLOW, BUSY].contains(&name) || want.scroll || want.only_read;
            let mut tries = 0;
            loop {
                let (before, began) = (ASKED.load(Ordering::SeqCst), Instant::now());
                // Glide's own windows would be those of process 1, and it has none.
                let mut found = serde_json::to_value(finder.find(1, &wanted)).unwrap();
                found["asked"] = (ASKED.load(Ordering::SeqCst) - before).into();
                found["took"] = (began.elapsed().as_millis() as u64).into();
                tries += 1;
                if is_slow || tries == 4 || began.elapsed() < Duration::from_millis(300) {
                    break found;
                }
            }
        });
        all.insert(name, found.collect::<Vec<_>>());
        take_down(&up);
    }
    std::fs::write(out, serde_json::to_string(&all).unwrap()).unwrap();
}

/// What was found on every made-up screen.
fn all_found() -> &'static HashMap<String, Vec<serde_json::Value>> {
    static ALL: OnceLock<HashMap<String, Vec<serde_json::Value>>> = OnceLock::new();
    ALL.get_or_init(|| {
        let start = |part: usize| {
            let mine = format!("glide-made-up-{}-{part}", std::process::id());
            let out = std::env::temp_dir().join(&mine);
            std::env::set_var("GLIDE_MADE_UP_TREES", &out);
            std::env::set_var("GLIDE_MADE_UP_PART", part.to_string());
            let test = "made_up_tree::on_a_hidden_desktop";
            let line = format!("\"{}\" --exact {test} --ignored --test-threads=1", std::env::current_exe().unwrap().display());
            let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
            let (mut line, mut desktop) = (wide(&line), wide(&mine));
            const EVERYTHING: u32 = 0x1000_0000;
            let mut process = PROCESS_INFORMATION::default();
            let hidden = unsafe {
                let hidden = CreateDesktopW(PCWSTR(desktop.as_ptr()), None, None, DESKTOP_CONTROL_FLAGS(0), EVERYTHING, None).unwrap();
                let start = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
                CreateProcessW(None, PWSTR(line.as_mut_ptr()), None, None, false, CREATE_NO_WINDOW, None, None, &start, &mut process).unwrap();
                hidden
            };
            (process, hidden, out)
        };
        let found = |(process, hidden, out): (PROCESS_INFORMATION, _, std::path::PathBuf)| -> HashMap<String, Vec<serde_json::Value>> {
            let mut code = 0;
            unsafe {
                WaitForSingleObject(process.hProcess, 240_000);
                let _ = GetExitCodeProcess(process.hProcess, &mut code);
                let _ = (CloseHandle(process.hProcess), CloseHandle(process.hThread), CloseDesktop(hidden));
            }
            assert_eq!(code, 0, "the process on the hidden desktop failed");
            let all = std::fs::read_to_string(&out).unwrap();
            let _ = std::fs::remove_file(&out);
            serde_json::from_str(&all).unwrap()
        };
        let parts: Vec<_> = (0..PARTS).map(start).collect();
        parts.into_iter().flat_map(found).collect()
    })
}

/// Every click ends up on the right thing, or the AI gets a closer look first.
fn holds(name: &str) {
    let wants = scene(name).wants;
    let found = &all_found()[name];
    assert_eq!(found.len(), wants.len());
    let mut wrong = Vec::new();
    for (want, answer) in wants.iter().zip(found) {
        let thing = &answer["found"];
        let how = thing["how"].as_str().unwrap_or(if answer["several"].is_null() { "nothing" } else { "several" });
        let at = (thing["x"].as_i64().unwrap_or(0) as i32, thing["y"].as_i64().unwrap_or(0) as i32);
        // For these, Glide clicks without asking the AI to look closer, unless it seems to be on another row.
        let clicks = answer["near"].is_null() && (matches!(how, "name" | "text" | "like" | "here" | "beside") || (want.exact && how == "other"));
        if (clicks && !inside_of(want.right, at)) || (!clicks && want.at_once) {
            wrong.push(format!("“{}” at {:?}: {how} {at:?} “{}”, and it’s in {:?}", want.words, want.at, thing["name"].as_str().unwrap_or(""), want.right));
        }
    }
    assert!(wrong.is_empty(), "{name}: {wrong:#?}");
}

/// What the AI looks for, where, whether it's grey and whether it's on.
#[allow(clippy::type_complexity)]
const GREY_AND_ON: [(&str, Option<(i32, i32)>, bool, Option<bool>); 10] = [
    ("Skicka", Some((160, 116)), true, None),
    ("Skicka", None, true, None),
    ("Avbryt", Some((320, 116)), false, None),
    (SILENT, Some((480, 116)), false, None),
    ("Kom ihåg mig", Some((110, 212)), false, Some(true)),
    ("Ljud", Some((110, 252)), false, Some(false)),
    ("Mörkt läge", Some((160, 316)), false, Some(true)),
    ("Varje dag", Some((410, 212)), false, Some(true)),
    ("Varje vecka", Some((410, 252)), false, Some(false)),
    ("Faktura 1451", Some((150, 420)), false, None),
];

/// Someone who says “Skicka” before the box above it has been filled in.
#[test]
fn what_is_grey_and_what_is_on_is_told() {
    holds("grey_and_on");
    for ((words, at, grey, on), answer) in GREY_AND_ON.iter().zip(&all_found()["grey_and_on"]) {
        let found = &answer["found"];
        assert_eq!((found["grey"] == true, found["on"].as_bool()), (*grey, *on), "“{words}” at {at:?}: {answer}");
    }
}

/// A browser only guesses the first time that anyone asks about a place.
#[test]
fn a_picture_that_is_read_may_be_grey_too() {
    holds("a_grey_picture");
    assert!(all_found()["a_grey_picture"].iter().all(|answer| answer["found"]["grey"] == true), "{:#?}", all_found()["a_grey_picture"]);
}

/// “Klar om 3 minuter” isn't “Klar”. Glide only gets to know where that is.
#[test]
fn a_longer_text_is_told_from_the_words_themselves() {
    let found = &all_found()["in_a_longer_text"];
    let near = |at: &serde_json::Value, x: i64| (at[0].as_i64().unwrap() - x).abs() < 30 && (at[1].as_i64().unwrap() - 207).abs() < 10;
    let places = found[0]["in_a_text"].as_array().unwrap();
    assert!([116, 720].iter().all(|x| places.iter().any(|at| near(at, *x))) && places.iter().all(|at| near(at, 116) || near(at, 720)), "{}", found[0]);
    assert!(found[1]["found"].is_object() && found[1]["in_a_text"].is_null(), "{}", found[1]);
}

/// The same for Windows' own buttons.
#[test]
fn older_programs_tell_it_too() {
    holds("an_older_dialog");
    for (n, (name, _, style, on)) in DIALOG_HAS.iter().enumerate() {
        let (found, ticks) = (&all_found()["an_older_dialog"][n]["found"], style.0 & 0xf != 0);
        assert_eq!((found["grey"] == true, found["on"].as_bool()), (*style == WS_DISABLED, ticks.then_some(*on)), "“{name}”: {found}");
    }
}

/// “Leta upp Örebro i listan”. Only the app knows where that is.
#[test]
fn only_what_cant_be_anything_else_is_found_without_an_ai() {
    holds("the_only_one");
    holds("the_only_one_in_a_menu");
}

#[test]
fn an_app_can_be_asked_to_scroll_to_something() {
    holds("long_list");
    holds("an_older_list");
    holds("a_low_list");
    holds("a_list_that_makes_its_rows");
    holds("bills");
    holds("under_cookies");
    holds("hidden_menus");
    // Glide stops the helper after 2.5 seconds, and then nobody can tell where anything is.
    let took = all_found()["hidden_menus"][0]["took"].as_u64().unwrap();
    assert!(took < 2000, "{took}");
}

/// The same words may be in another window, in another list or in the middle of a heading.
#[test]
fn only_the_list_that_is_pointed_at_is_looked_through() {
    for name in ["list_behind", "two_lists", "text_rows"] {
        holds(name);
    }
    let found = |name: &str| &all_found()[name];
    let how = |n: usize| found("list_behind")[n]["found"]["how"].as_str().unwrap();
    assert_eq!([how(0), how(4)], ["like", "name"], "the middle of a heading isn't the town");
    // It says how much more of the list there is, and when it had to go outside it.
    let pane = |n: usize| ["above", "below"].map(|part| found("two_lists")[n]["pane"][part].as_f64().map(|part| (part * 10.0).round()));
    assert_eq!([pane(0), pane(2), pane(4)], [[None, None], [Some(0.0), Some(8.0)], [Some(8.0), Some(0.0)]]);
    // The wheel does nothing for a box with a few pixels more than it shows.
    holds("a_full_box");
    assert_eq!(found("a_full_box")[0]["pane"]["height"], 620, "it's the page that scrolls");
    let empty = |n: usize| (found("two_lists")[n]["empty"].as_f64().unwrap() * 10.0).round();
    assert_eq!([empty(1), empty(2)], [0.0, 6.0]);
    // Each of them is one and the same all the time.
    let id = |n: usize| found("two_lists")[n]["pane"]["id"].as_u64().filter(|id| *id != 0).unwrap();
    assert!(id(2) == id(4) && id(1) != id(2));
    let elsewhere = |n: usize| found("text_rows")[n]["elsewhere"] == true;
    assert!(!elsewhere(0) && elsewhere(2));
}

/// Glide only scrolls away from what the AI points at when that is another row.
#[test]
fn another_row_in_a_list_is_known_as_one() {
    holds("arrow");
    let is_a_row = |name: &str, n: usize| all_found()[name][n]["found"]["row"] == true;
    assert!(is_a_row("long_list", 0) && is_a_row("arrow", 1) && !is_a_row("arrow", 0));
}

#[test]
fn what_is_nearby_is_found_by_its_name() {
    holds("simple");
    holds("save");
}

/// The cross on a message, and never the one that closes the window with all its tabs.
#[test]
fn a_cross_only_counts_right_beside_the_place() {
    holds("banner");
    holds("banner_without_names");
    holds("panel");
    holds("classic");
    holds("close_below");
}

#[test]
fn a_switch_is_pressed_also_when_the_ai_points_at_its_words() {
    holds("switches");
    holds("switches_left");
}

#[test]
fn a_row_in_a_list_comes_before_a_link_beside_it() {
    holds("menu_beside");
}

/// Both have the same name, and the rest of the cell does nothing.
#[test]
fn a_link_in_a_cell_is_clicked_and_not_the_cell() {
    holds("links_in_cells");
}

#[test]
fn a_row_in_an_older_list_is_clicked_by_its_name() {
    holds("old_list");
}

#[test]
fn a_box_without_a_name_is_what_its_row_says() {
    holds("boxes_in_rows");
    holds("mail");
    holds("linked_names");
}

#[test]
fn a_box_in_another_panel_is_never_ticked_by_mistake() {
    holds("two_panels");
}

#[test]
fn what_is_in_a_card_and_beside_a_box_is_told_apart() {
    holds("choices");
}

#[test]
fn of_two_close_to_each_other_a_closer_look_tells() {
    holds("small_ones");
}

/// An AI reads better than it measures, so the words on a row say which one it is.
#[test]
fn a_button_that_is_on_every_row_is_known_by_what_stands_beside_it() {
    holds("customers");
    holds("touching_rows");
    holds("high_rows");
    // What the AI gets to look closer at is where that one is, and not where it pointed.
    let hers = [340, 308, 80, 34];
    for (n, [left, top, width, height]) in [(3, hers), (4, [430, 458, 70, 34]), (5, hers), (6, hers), (7, hers)] {
        let answer = &all_found()["high_rows"][n];
        let near = (answer["near"][0].as_i64().unwrap_or(0) as i32, answer["near"][1].as_i64().unwrap_or(0) as i32);
        assert!(inside_of([left, top, width, height], near), "{n}: {answer}");
    }
    // It says more after a closer look, and points right at the button.
    let last = all_found()["customers"].last().unwrap();
    assert_eq!(last["found"]["how"], "name", "{last}");
    holds("order");
    holds("days");
    holds("slow");
    holds("only_a_picture");
}

#[test]
fn the_same_words_on_several_cards_need_a_closer_look() {
    holds("cards");
    holds("cards_in_words");
    holds("rows_of_cards");
    holds("rows_of_cards_in_boxes");
    holds("news_in_a_column");
    // It gets to look closer at the card that it named. When it points right at another, only
    // the box around a card says surely what belongs to it.
    for (scene, n, [left, top, width, height]) in [
        ("rows_of_cards", 4, [60, 180, 60, 20]), ("rows_of_cards", 6, [620, 180, 60, 20]), ("rows_of_cards_in_boxes", 7, [60, 180, 60, 20]),
        ("rows_of_cards_in_boxes", 9, [340, 400, 60, 20]),
    ] {
        let answer = &all_found()[scene][n];
        let near = (answer["near"][0].as_i64().unwrap_or(0) as i32, answer["near"][1].as_i64().unwrap_or(0) as i32);
        assert!(inside_of([left, top, width, height], near), "{n}: {answer}");
    }
}

/// The words may well be somewhere else on the page too, level with another button.
#[test]
fn the_same_words_in_a_menu_never_decide_which_button_it_is() {
    holds("menu_and_sections");
    holds("menu_and_sections_far");
    holds("long_menu");
    holds("sections_in_boxes");
    holds("two_columns");
}

#[test]
fn a_name_may_be_for_more_rows_than_the_one_that_it_is_level_with() {
    holds("merged_cells");
    holds("merged_in_a_table");
    holds("folder_and_heading");
    holds("folder_in_a_tree");
    holds("one_heading");
    holds("one_heading_in_a_box");
    holds("the_same_customer");
    holds("edit_profile");
    holds("videos");
    holds("week");
    holds("week_in_a_table");
}

#[test]
fn a_heart_on_a_picture_belongs_to_the_name_below_it() {
    holds("hearts");
    holds("hearts_in_cards");
    holds("hearts_on_links");
}

/// The AI gets to look closer where it points, and not at another one that the words may be about.
#[test]
fn a_closer_look_is_never_at_the_wrong_card() {
    for name in ["menu_and_sections", "menu_and_sections_far", "long_menu", "two_columns", "merged_cells", "merged_in_a_table", "folder_and_heading", "hearts", "one_heading", "only_drawn"] {
        for (want, answer) in scene(name).wants.iter().zip(&all_found()[name]).filter(|(want, _)| want.right != NOWHERE) {
            let near = answer["near"].as_array().map(|at| (at[0].as_i64().unwrap() as i32, at[1].as_i64().unwrap() as i32));
            assert!(near.is_none_or(|near| inside_of(want.right, near)), "{name}: “{}” at {:?}: {answer}", want.words, want.at);
        }
    }
}

/// In a live test an AI pointed right at the bin on the row that it named. It had no name, so the AI got a closer look
/// that didn't show what the rows are called, and then it pointed at the bin of another file.
fn place_in(answer: &serde_json::Value, what: &str) -> Option<(i32, i32)> {
    answer[what].as_array().map(|at| (at[0].as_i64().unwrap() as i32, at[1].as_i64().unwrap() as i32))
}

#[test]
fn a_picture_without_a_name_is_known_by_its_row() {
    for name in ["pictures_on_rows", "pictures_on_flat_rows", "pictures_on_cards", "images_in_cells", "nothing_in_cells", "a_week_of_images", "a_week_of_buttons"] {
        holds(name);
        // Nobody is ever sent to a picture on a wrong row.
        for (want, answer) in scene(name).wants.iter().zip(&all_found()[name]) {
            assert!(place_in(answer, "near").is_none_or(|near| inside_of(want.right, near)), "{name}: “{}” at {:?}: {answer}", want.words, want.at);
        }
    }
    // When it points at another row, it gets to look closer at the right one.
    for (scene, those) in [
        ("pictures_on_rows", &[6, 7, 8, 9, 10][..]), ("pictures_on_flat_rows", &[6, 7, 8, 9, 10]),
        ("images_in_cells", &[0, 1, 2]), ("nothing_in_cells", &[0, 1, 2]), ("a_week_of_images", &[4, 5]), ("a_week_of_buttons", &[4, 5]),
    ] {
        for n in those {
            assert!(place_in(&all_found()[scene][*n], "near").is_some(), "{scene} {n}: {}", all_found()[scene][*n]);
        }
    }
    // And hears where the name of it is, also when that can only be read.
    for (scene, n, name) in [
        ("pictures_on_rows", 6, [36, 264, 90, 20]), ("pictures_on_flat_rows", 11, [36, 264, 90, 20]), ("drawn_rows", 0, [36, 266, 88, 14]),
        // A name in a cell that is as high as three rows is on the row that it points at.
        ("a_week_of_images", 1, [36, 174, 80, 2]), ("a_week_of_images", 2, [36, 274, 80, 2]),
        // But the heading of a card isn't level with what is further down on it.
        ("dots_and_a_heart_on_a_card", 0, [376, 118, 80, 20]),
    ] {
        let answer = &all_found()[scene][n];
        assert!(place_in(answer, "mark").is_some_and(|mark| inside_of(name, mark)), "{scene} {n}: {answer}");
    }
}

/// The name may be further up, on another line or on another row that is hers, too. So when the AI has looked closely
/// at a picture, that is the one.
#[test]
fn a_click_is_never_moved_to_another_picture() {
    for name in [
        "a_bin_below_the_dots", "a_bin_below_the_dots_in_a_list", "dots_and_a_heart_on_a_card", "a_bar_above_the_list", "only_the_first_has_her_name",
        "her_and_her_too", "plus_and_minus", "words_on_the_rows", "dots_on_flat_cards", "dots_on_cards", "a_menu_in_another_order", "a_menu_beside_flat_rows",
        "a_star_and_a_bin", "a_star_and_a_bin_on_flat_rows", "hearts_between_flat_cards", "two_even_lines", "two_even_lines_with_words", "two_lists_beside_each_other",
        "chats_beside_mails",
    ] {
        holds(name);
        for (want, answer) in scene(name).wants.iter().zip(&all_found()[name]) {
            assert!(place_in(answer, "near").is_none_or(|near| name == "words_on_the_rows" && inside_of(want.right, near)), "{name}: “{}” at {:?}: {answer}", want.words, want.at);
        }
    }
}

/// Something else on the page may have those very words. When the AI points right at a picture, and that is on the row that
/// it says, the picture is what it means.
#[test]
fn a_picture_that_is_pointed_at_comes_before_words_somewhere_else() {
    holds("a_word_drawn_on_a_button");
    for name in ["words_above_the_list", "a_column_called_favourites", "a_menu_that_is_level_with_the_rows", "a_menu_that_is_level_with_flat_rows", "a_folder_called_the_bin"] {
        holds(name);
    }
}

#[test]
fn the_same_button_for_somebody_else_is_never_clicked_at_once() {
    holds("a_row_without_a_name");
    holds("words_on_flat_cards");
}

/// “Karin Ek” may be the one on the first row, and just as well “Karin Ek (du)” where it points.
#[test]
fn where_a_name_stands_is_only_told_when_that_is_clear() {
    holds("a_menu_beside_pictures");
    for (scene, n) in [("her_and_her_too", 0), ("a_menu_beside_pictures", 1), ("chats_beside_mails", 0), ("chats_beside_mails", 1), ("chats_beside_mails", 2), ("chats_beside_mails", 3)] {
        assert!(all_found()[scene][n]["mark"].is_null(), "{scene} {n}: {}", all_found()[scene][n]);
    }
    // The list where the AI points is meant when it's a row off there.
    let answer = &all_found()["a_menu_beside_pictures"][0];
    assert!(place_in(answer, "near").is_none_or(|near| inside_of([880, 255, 40, 40], near)), "{answer}");
    assert!(place_in(answer, "mark").is_none_or(|mark| inside_of([260, 265, 80, 20], mark)), "{answer}");
}

#[test]
fn words_that_can_only_be_read_come_before_a_button_far_away() {
    holds("only_drawn");
}

#[test]
fn a_bin_that_is_called_what_its_row_is_belongs_to_that_row() {
    holds("named_bins");
    holds("numbered_bins");
    holds("named_hearts");
    holds("budgets");
}

#[test]
fn a_field_that_is_only_called_something_like_it_may_be_beside_the_right_thing() {
    holds("field_and_button");
    holds("toolbar");
}

#[test]
fn an_icon_on_a_row_isnt_the_button_above_it() {
    holds("bins");
}

/// “Stäng” is also the usual name for a cross, and “Stäng fönster” begins with it.
#[test]
fn the_very_name_comes_before_one_that_only_begins_with_it() {
    holds("menus");
    holds("neighbours");
}

#[test]
fn a_button_that_says_close_is_no_cross() {
    holds("crosses");
    holds("dialog");
}

#[test]
fn words_at_the_place_come_before_a_button_further_away() {
    holds("banner_in_words");
    holds("folders");
    holds("no_names");
}

#[test]
fn a_file_is_dragged_by_its_name() {
    holds("files");
}

#[test]
fn a_box_in_a_row_can_be_ticked() {
    holds("rows");
}

#[test]
fn an_open_folder_is_not_what_is_in_its_middle() {
    holds("tree");
}

#[test]
fn an_icon_has_not_moved_to_a_heading() {
    holds("icon_and_heading");
}

#[test]
fn names_that_are_nearly_the_same_are_told_apart() {
    holds("names");
}

#[test]
fn a_tab_is_never_closed_by_mistake() {
    holds("tabs");
}

#[test]
fn an_icon_is_known_by_its_picture() {
    holds("signs");
    holds("trash");
}

/// “Räkna ut 7 × 8” on the calculator.
#[test]
fn the_keys_of_a_calculator_are_known_by_what_is_written_on_them() {
    holds("calculator");
}

/// “Kopiera länk” right after a name isn't “Kopiera” at the end of its row.
#[test]
fn one_that_says_more_never_comes_before_the_very_name() {
    holds("copy_and_copy_link");
    holds("two_pencils");
    holds("pencils_on_cards");
    holds("one_profile");
    holds("a_profile_with_more");
    holds("one_in_a_row");
    holds("a_button_in_another");
    holds("a_single_row");
    // But “Ta bort 1042” is hers, and “Ta bort” is for all of them.
    holds("two_for_all");
}

/// “Karin Ek (du)” beside the button that the AI points right at is her, also when just
/// “Karin Ek” stands somewhere else.
#[test]
fn a_longer_name_beside_the_place_counts_too() {
    for name in ["herself_in_the_list", "a_longer_name_on_a_card", "just_her_name_in_the_menu", "a_menu_beside_sections", "a_menu_and_a_flat_table", "buttons_close_to_the_menu", "are_you_sure", "chat_on_a_page"] {
        holds(name);
        // And it never gets to look closer at the other one.
        for (want, answer) in scene(name).wants.iter().zip(&all_found()[name]) {
            let near = answer["near"].as_array().map(|at| (at[0].as_i64().unwrap() as i32, at[1].as_i64().unwrap() as i32));
            assert!(near.is_none_or(|near| inside_of(want.right, near)), "{name}: “{}” at {:?}: {answer}", want.words, want.at);
        }
    }
}

/// On a page without boxes, the words may stand above the thing or below it.
#[test]
fn words_above_or_below_it_count_without_a_box_too() {
    for name in ["flat_sections", "flat_cards", "flat_high_cards", "flat_names_below", "flat_about_her", "flat_list_and_section"] {
        holds(name);
        for (want, answer) in scene(name).wants.iter().zip(&all_found()[name]) {
            assert!(answer["near"].is_null(), "{name}: “{}” at {:?}: {answer}", want.words, want.at);
        }
    }
}

#[test]
fn a_picture_with_the_name_doesnt_hide_whose_row_it_is() {
    holds("people_with_pictures");
}

#[test]
fn of_two_that_are_hers_the_place_tells_which() {
    holds("one_is_chosen");
}

#[test]
fn an_answer_isnt_the_comment_that_it_is_for() {
    holds("answers");
}

#[test]
fn a_heart_isnt_the_button_beside_it_that_saves() {
    holds("heart_and_save");
    holds("hearts_with_words");
}

#[test]
fn words_that_are_written_there_come_before_a_button_called_something_like_them() {
    holds("written_words");
    // But a single letter may be anything.
    holds("a_letter");
}

/// Then only what stands there and what is at the place count, and nobody asks for the rest.
#[test]
fn a_slow_app_can_still_be_read() {
    holds("too_slow_to_tell");
    let found = &all_found()["too_slow_to_tell"];
    let slowest = found.iter().map(|answer| answer["took"].as_u64().unwrap()).max().unwrap();
    assert!(slowest < 1000, "it took {slowest} ms");
    assert!(found[2]["pane"]["below"].as_f64().unwrap() > 1.0, "the list itself is quick to tell: {}", found[2]);
    holds("a_slow_page");
    holds("slow_buttons");
    holds("slow_reports");
    holds("slow_boxes");
    holds("slow_files");
}

/// The AI gets a closer look, and nobody can see in that what the rows are called.
#[test]
fn a_slow_app_doesnt_keep_the_ai_from_hearing_which_row_is_which() {
    holds("slow_bins");
    let marks: Vec<_> = all_found()["slow_bins"].iter().map(|answer| answer["mark"][1].as_i64()).collect();
    assert_eq!(marks, [Some(300), Some(300), Some(300), None]);
}

/// The right words may be there without anyone being able to read them, and the same ones on the
/// next card.
#[test]
fn words_that_are_only_read_never_pull_a_click_to_another_card() {
    holds("cards_that_are_drawn");
    holds("buttons_in_colors");
    holds("names_alike_that_are_drawn");
    holds("the_same_on_every_row");
}

/// Someone looks for “Spara”, which can only be read in the picture as it is, and “Spara som” in both.
#[test]
fn a_part_of_a_longer_name_doesnt_end_the_search_for_all_of_it() {
    holds("a_name_beside_a_longer_one");
    assert_eq!(all_found()["a_name_beside_a_longer_one"][0]["found"]["how"], "text");
}

/// Nobody can read it, but the page tells that it's “Redigera profilen”. A text further down says
/// nothing about that.
#[test]
fn a_picture_is_known_by_its_name_when_a_text_has_the_word_too() {
    holds("a_picture_with_more_in_its_name");
}

#[test]
fn a_link_may_say_more_than_the_ai_does() {
    holds("a_link_in_a_text");
}

/// A page that has moved is known by where its words are now.
#[test]
fn a_button_hasnt_moved_because_its_word_is_hard_to_read() {
    holds("a_word_that_is_missed");
    holds("a_link_that_has_moved");
}

/// It answers in 0.2 seconds, and after 2.5 Glide gives up on a search.
#[test]
fn a_busy_app_only_gets_a_few_questions() {
    for name in ["busy", "busy_pictures"] {
        holds(name);
        for (want, answer) in scene(name).wants.iter().zip(&all_found()[name]) {
            assert!(answer["asked"].as_u64().unwrap() <= 9 && answer["took"].as_u64().unwrap() < 2300, "“{}” at {:?}, exact: {}: {answer}", want.words, want.at, want.exact);
        }
    }
}
