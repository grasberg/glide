//! A made-up PC for tests: two screens, some windows, and a person who may use the
//! mouse and the keys. Time is real. What happens on it is written down.

use crate::servers::{Answer, FoundControl, How, Pane, UiaControlItem};
use glide_core::bounds::{BoxRect, FocusField, FocusSnapshot};
use glide_core::imgcodec::DecodedRgb;
use glide_core::lang::Said;
use glide_core::look::{Area, Glance, Patch, Seen, Strip};
use glide_core::open::{Opened, Thing};
use glide_core::system::{Clicked, FrontApp, MonitorRect, Used, WindowInfo};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

type Tried<T> = Result<T, &'static str>;
type Happens = Box<dyn FnOnce(&mut World) + Send>;
type LeadsTo = Box<dyn FnMut(&mut World, &str) + Send>;
type Finds = Box<dyn FnMut(&str, Option<(i32, i32)>, bool) -> Answer + Send>;

/// One of the windows. The first one in the list is in front.
#[derive(Debug, Clone, Default)]
pub struct Window {
    pub id: u64,
    pub app: &'static str,
    pub pid: u32,
    pub screen: usize,
    /// The box in it that has the keyboard, and whether one can write there.
    pub field: Option<(&'static str, bool)>,
}

#[derive(Default)]
pub struct World {
    pub windows: Vec<Window>,
    /// The screens that are plugged in.
    pub screens: Vec<MonitorRect>,
    /// What was done, in order, such as “click 1024,432” and “press enter in 7”.
    pub did: Vec<String>,
    /// What has been typed in each window.
    pub typed: BTreeMap<u64, String>,
    /// What input leads to. It gets the line that was written in `did`.
    pub leads_to: Option<LeadsTo>,
    /// What the helper that reads buttons finds. Without this, everything is where
    /// it's said to be.
    pub finds: Option<Finds>,
    /// What an app can scroll to when it's asked, and what that leads to.
    pub further_down: BTreeMap<String, Happens>,
    /// That is outside the list that was pointed at.
    pub elsewhere: bool,
    /// Where words can be seen that are too far from the place for a click.
    pub in_sight: Option<(i32, i32)>,
    /// The list there, when the app tells about it, and how much of it has nothing to read.
    pub pane: Option<Pane>,
    pub empty: f64,
    /// What the helper was told stands beside the last thing it looked for.
    pub beside: String,
    /// Names that the older look at a button gives, by pixel.
    pub names: BTreeMap<(i32, i32), &'static str>,
    pub pointer: (i32, i32),
    pub asks_permission: bool,
    /// How long an app takes to show its window. By name, and with the window.
    pub apps: BTreeMap<String, (Duration, Window)>,
    /// What the app is really called, when it isn't what was asked for.
    pub called: Option<String>,
    /// What someone may be heard to say, and the app that is called almost that.
    pub almost: Option<(&'static str, &'static str)>,
    /// Its window is only a splash screen.
    pub splash: bool,
    /// Which window is Windows' own desktop. It lies behind the others, on all screens.
    pub desktop: Option<u64>,
    /// Screens where another window hides all of it.
    pub covered: Vec<usize>,
    /// What happens while the helper finds out what has the keyboard.
    pub meanwhile: Option<Happens>,
    /// What happens when the first letter has been typed.
    pub as_it_types: Option<Happens>,
    /// How long it takes to look at the screen, or for its buttons, for a PC that is busy.
    pub a_look_takes: Duration,
    /// How many pictures of a screen have been taken, and how many times anyone has asked what has the
    /// keyboard.
    pub pictures: usize,
    pub asked_for_focus: usize,
    /// Which window a dialog belongs to.
    pub owners: BTreeMap<u64, u64>,
    /// Windows that stay on top, such as a film in a corner. Windows lists them first.
    pub on_top: Vec<u64>,
    /// Menus that are windows of their own. They are over the others and never in front.
    pub menus: Vec<u64>,
    /// Windows that show a web page.
    pub pages: Vec<u64>,
    /// Windows that lie over both screens, with the most of them on `screen`.
    pub wide: Vec<u64>,
    /// Where Glide's own windows have been out of the way for a click.
    pub let_through: Vec<(i32, i32)>,
    /// Where the box with the keyboard is on the first screen, in pixels. Otherwise it's a document that fills
    /// most of the window.
    pub field_at: Option<[i32; 4]>,
    boxes: Vec<(usize, [usize; 4], u8)>,
    /// A film that plays on a screen: left, top, width and height. It never looks the same
    /// twice.
    pub film: Option<(usize, [usize; 4])>,
    frame: Cell<u8>,
    later: Vec<(Instant, Happens)>,
    presses: u64,
    pressed: Option<Instant>,
    /// How many times something has been copied. It takes so many milliseconds, or `None` when nothing
    /// is marked. It's 0 when Windows doesn't tell.
    pub copies: u32,
    pub copying: Option<u64>,
    /// The person holds down Ctrl or the like.
    pub holds: bool,
    escape: bool,
}

impl World {
    /// Let something happen in so many milliseconds.
    pub fn after(&mut self, ms: u64, happens: impl FnOnce(&mut World) + Send + 'static) {
        self.later.push((Instant::now() + Duration::from_millis(ms), Box::new(happens)));
    }

    /// Put a window in front. A new one comes up.
    pub fn bring(&mut self, window: Window) {
        self.windows.retain(|w| w.id != window.id);
        self.windows.insert(0, window);
    }

    pub fn bring_id(&mut self, id: u64) {
        if let Some(at) = self.windows.iter().position(|w| w.id == id) {
            let window = self.windows.remove(at);
            self.windows.insert(0, window);
        }
    }

    /// Something shows on a screen: left, top, width, height and shade.
    pub fn paint(&mut self, screen: usize, place: [usize; 4], shade: u8) {
        self.boxes.push((screen, place, shade));
    }

    /// The person presses a key or a mouse button.
    pub fn person_presses(&mut self) {
        self.presses += 1;
        self.pressed = Some(Instant::now());
    }

    pub fn person_presses_escape(&mut self) {
        self.escape = true;
    }

    fn front(&self) -> Option<&Window> {
        self.windows.iter().find(|w| !self.menus.contains(&w.id))
    }

    fn picture(&self, screen: usize, (left, top): (usize, usize), (w, h): (usize, usize)) -> Vec<u8> {
        let mut bgra = vec![235u8; w * h * 4];
        let film = self.film.map(|(screen, place)| {
            self.frame.set(self.frame.get().wrapping_add(60));
            (screen, place, self.frame.get())
        });
        for (_, [l, t, bw, bh], shade) in self.boxes.iter().chain(&film).filter(|b| b.0 == screen) {
            for y in (*t).max(top)..(t + bh).min(top + h) {
                let from = (*l).clamp(left, left + w) - left;
                let to = (l + bw).clamp(left, left + w) - left;
                bgra[((y - top) * w + from) * 4..((y - top) * w + to) * 4].fill(*shade);
            }
        }
        bgra
    }
}

#[derive(Clone)]
pub struct Desktop(Arc<Mutex<World>>);

pub const SCREENS: [MonitorRect; 2] = [
    MonitorRect { index: 0, primary: true, x: 0, y: 0, width: 2560, height: 1440, work_x: 0, work_y: 0, work_width: 2560, work_height: 1380 },
    MonitorRect { index: 1, primary: false, x: 2560, y: 95, width: 1920, height: 1080, work_x: 2560, work_y: 95, work_width: 1920, work_height: 1032 },
];

impl Default for Desktop {
    /// Two windows, and the first one is in front.
    fn default() -> Self {
        let window = |id, app, screen| Window { id, app, pid: 1000 + id as u32, screen, field: Some(("text", true)) };
        let windows = vec![window(100, "letter.exe", 0), window(200, "chat.exe", 1)];
        Self(Arc::new(Mutex::new(World { windows, screens: SCREENS.to_vec(), pointer: (5, 5), copies: 1, copying: Some(20), ..Default::default() })))
    }
}

impl Desktop {
    /// The PC as it is now, with everything that was to happen by now. Only once in a
    /// statement, since what it gives is kept until the end of that.
    pub fn world(&self) -> MutexGuard<'_, World> {
        let began = Instant::now();
        let mut world = loop {
            match self.0.try_lock() {
                Ok(world) => break world,
                Err(TryLockError::Poisoned(broken)) => break broken.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    assert!(began.elapsed() < Duration::from_secs(10), "the same test has it already");
                    std::thread::sleep(Duration::from_micros(200));
                }
            }
        };
        while let Some(due) = (0..world.later.len()).filter(|i| world.later[*i].0 <= Instant::now()).min_by_key(|i| world.later[*i].0) {
            let (_, happens) = world.later.remove(due);
            happens(&mut world);
        }
        world
    }

    fn does(&self, what: String) {
        let mut world = self.world();
        world.did.push(what.clone());
        if let Some(mut leads_to) = world.leads_to.take() {
            leads_to(&mut world, &what);
            world.leads_to.get_or_insert(leads_to);
        }
    }

    pub fn enum_monitors(&self) -> Vec<MonitorRect> {
        self.world().screens.clone()
    }

    pub fn monitor_scale(&self, mon: MonitorRect) -> f32 {
        if mon.index == 0 { 1.25 } else { 1.0 }
    }

    pub fn monitor_at(&self, x: i32, y: i32) -> Option<MonitorRect> {
        SCREENS.into_iter().find(|m| (m.x..m.x + m.width).contains(&x) && (m.y..m.y + m.height).contains(&y))
    }

    pub fn monitor_for_window(&self, window: u64) -> Option<MonitorRect> {
        self.world().windows.iter().find(|w| w.id == window).map(|w| SCREENS[w.screen])
    }

    pub fn is_desktop(&self, window: u64) -> bool {
        self.world().desktop == Some(window)
    }

    pub fn see_monitor(&self, mon: MonitorRect) -> Tried<Seen> {
        let (w, h) = (mon.width as usize / 8, mon.height as usize / 8);
        let all = self.world().picture(mon.index, (0, 0), (mon.width as usize, mon.height as usize));
        let pixel = |at: usize| (at / w * 8 * mon.width as usize + at % w * 8) * 4;
        let rgb = (0..w * h).flat_map(|at| [all[pixel(at)], all[pixel(at) + 1], all[pixel(at) + 2]]).collect();
        let takes = {
            let mut world = self.world();
            world.pictures += 1;
            world.a_look_takes
        };
        std::thread::sleep(takes);
        Ok(Seen { screen: mon.index, windows: Default::default(), picture: DecodedRgb { width: w, height: h, rgb } })
    }

    pub fn look_closer(&self, mon: MonitorRect, _area: Area) -> Option<DecodedRgb> {
        self.see_monitor(mon).ok().map(|seen| seen.picture)
    }

    pub fn glance_at(&self, mon: MonitorRect) -> Option<Glance> {
        if self.world().asks_permission {
            return None;
        }
        let (w, h) = (mon.width as usize, mon.height as usize);
        let glance = Glance::of(&self.world().picture(mon.index, (0, 0), (w, h)), w, h);
        let takes = self.world().a_look_takes;
        if !takes.is_zero() {
            std::thread::sleep(takes);
        }
        glance
    }

    pub fn patch_at(&self, x: i32, y: i32) -> Option<Patch> {
        let mon = self.monitor_at(x, y)?;
        let corner = (((x - mon.x - 48).max(0)) as usize, ((y - mon.y - 16).max(0)) as usize);
        Some(Patch(self.world().picture(mon.index, corner, (96, 32))))
    }

    pub fn strip_at(&self, mon: MonitorRect, x: i32) -> Option<Strip> {
        let left = (x - mon.x - Strip::WIDTH as i32 / 2).clamp(0, mon.width - Strip::WIDTH as i32) as usize;
        Some(Strip::of(&self.world().picture(mon.index, (left, 0), (Strip::WIDTH, mon.height as usize)), Strip::WIDTH))
    }

    pub fn copy_region_to_clipboard(&self, _mon: MonitorRect, _x: f64, _y: f64, _w: f64, _h: f64) -> Tried<()> {
        self.does("copy".into());
        Ok(())
    }

    pub fn active_window(&self) -> u64 {
        self.world().front().map_or(0, |w| w.id)
    }

    pub fn active_window_pid(&self) -> u32 {
        self.world().front().map_or(0, |w| w.pid)
    }

    /// Windows cover all of their screen.
    pub fn window_at(&self, x: i32, y: i32) -> u64 {
        let screen = self.monitor_at(x, y).map(|m| m.index);
        let world = self.world();
        world.windows.iter().find(|w| Some(w.screen) == screen || world.wide.contains(&w.id)).map_or(0, |w| w.id)
    }

    /// Also when a dialog that belongs to it is.
    pub fn in_front(&self, window: u64) -> bool {
        let front = self.active_window();
        front == window || self.world().owners.get(&front) == Some(&window)
    }

    pub fn root_owner(&self, window: u64) -> u64 {
        self.world().owners.get(&window).copied().unwrap_or(window)
    }

    pub fn lies_on(&self, window: u64, screen: usize) -> bool {
        let world = self.world();
        world.wide.contains(&window) || world.windows.iter().any(|w| w.id == window && w.screen == screen)
    }

    pub fn shows_desktop(&self, screen: usize) -> bool {
        !self.world().covered.contains(&screen)
    }

    pub fn is_shown(&self, window: u64) -> bool {
        self.world().windows.iter().any(|w| w.id == window)
    }

    pub fn bring_forward(&self, window: u64, _stop: &dyn Fn() -> bool) -> bool {
        self.world().did.push(format!("forward {window}"));
        self.world().bring_id(window);
        self.in_front(window)
    }

    pub fn list_windows(&self, but_of: u32) -> Vec<WindowInfo> {
        let world = self.world();
        let info = |w: &Window| WindowInfo {
            hwnd: w.id,
            pid: w.pid,
            exe_name: w.app.into(),
            path: format!(r"C:\Made up\{}", w.app),
            title: w.app.trim_end_matches(".exe").into(),
            minimized: false,
            monitor_index: w.screen,
            framed: true,
            on_top: world.on_top.contains(&w.id),
        };
        let mut windows: Vec<WindowInfo> = world.windows.iter().filter(|w| w.pid != but_of && world.desktop != Some(w.id) && !world.menus.contains(&w.id)).map(info).collect();
        windows.sort_by_key(|w| !w.on_top);
        windows
    }

    pub fn is_taskbar_window(&self, _window: u64) -> bool {
        false
    }

    pub fn is_asking_permission(&self) -> bool {
        self.world().asks_permission
    }

    pub fn out_of_reach(&self, window: u64) -> bool {
        self.world().windows.iter().any(|w| w.id == window && w.app == "admin.exe")
    }

    pub fn middle_of(&self, window: u64) -> Option<(i32, i32)> {
        self.monitor_for_window(window).map(|m| (m.x + m.width / 2, m.y + m.height / 2))
    }

    pub fn front_app(&self) -> Option<FrontApp> {
        self.app_of(self.active_window())
    }

    pub fn app_of(&self, window: u64) -> Option<FrontApp> {
        let world = self.world();
        let window = world.windows.iter().find(|w| w.id == window)?;
        Some(FrontApp { id: window.app.into(), name: window.app.trim_end_matches(".exe").into(), pid: window.pid })
    }

    pub fn wait_for_keys(&self, _patience: Duration, _stop: &dyn Fn() -> bool) {}

    pub fn wait_for_free_keys(&self, patience: Duration, stop: &dyn Fn() -> bool) {
        let began = Instant::now();
        while self.holds_something() && began.elapsed() < patience && !stop() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn cursor_pixels(&self) -> Tried<(i32, i32)> {
        Ok(self.world().pointer)
    }

    pub fn move_cursor(&self, x: i32, y: i32) -> Tried<()> {
        self.world().pointer = (x, y);
        Ok(())
    }

    pub fn let_through(&self, places: &[(i32, i32)]) -> Box<()> {
        self.world().let_through.extend(places);
        Box::default()
    }

    pub fn send_click(&self, x: i32, y: i32, right: bool, count: usize, rest: Duration, ready: &mut dyn FnMut() -> bool) -> Tried<Clicked> {
        self.world().pointer = (x, y);
        std::thread::sleep(rest.min(Duration::from_millis(30)));
        if !ready() {
            return Ok(Clicked::NotNow);
        }
        let under = self.window_at(x, y);
        self.world().bring_id(under);
        let what = if right { "right click" } else if count == 2 { "double click" } else { "click" };
        self.does(format!("{what} {x},{y}"));
        Ok(Clicked::Yes)
    }

    pub fn send_drag(&self, from: (i32, i32), to: (i32, i32), _time: Duration, _stop: &dyn Fn() -> bool, _on_frame: &mut dyn FnMut(i32, i32)) -> Tried<()> {
        self.world().pointer = to;
        self.does(format!("drag {},{} to {},{}", from.0, from.1, to.0, to.1));
        Ok(())
    }

    pub fn send_scroll(&self, dy: i32, stop: &dyn Fn() -> bool) {
        if !stop() {
            self.does(format!("scroll {dy}"));
        }
    }

    pub fn send_chord(&self, keys: &str) -> Tried<()> {
        let window = self.active_window();
        self.does(format!("press {keys} in {window}"));
        let mut world = self.world();
        if let Some(ms) = world.copying.filter(|_| matches!(keys, "ctrl+c" | "ctrl+x")) {
            world.after(ms, |w| w.copies += 1);
        }
        Ok(())
    }

    pub fn times_copied(&self) -> u32 {
        self.world().copies
    }

    pub fn is_a_page(&self) -> bool {
        let front = self.active_window();
        self.world().pages.contains(&front)
    }

    /// One character every other millisecond, in whatever window is in front then.
    pub fn type_text(&self, text: &str, _pause: Duration, ends: &mut dyn FnMut() -> bool) -> (usize, Tried<()>) {
        let mut done = 0;
        for c in text.chars() {
            if ends() {
                break;
            }
            let window = self.active_window();
            let mut world = self.world();
            world.typed.entry(window).or_default().push(c);
            if let Some(happens) = world.as_it_types.take() {
                happens(&mut world);
            }
            drop(world);
            done += c.len_utf8();
            std::thread::sleep(Duration::from_millis(2));
        }
        self.does(format!("type {}", &text[..done]));
        (done, Ok(()))
    }

    pub fn clicks_count(&self) -> u64 {
        self.world().presses
    }

    pub fn holds_something(&self) -> bool {
        self.world().holds
    }

    pub fn notice_presses(&self) {}

    pub fn just_pressed(&self) -> bool {
        self.world().pressed.is_some_and(|at| at.elapsed() < Duration::from_secs(1))
    }

    /// The program that a window belongs to.
    pub fn program_of(&self, window: u64) -> String {
        self.world().windows.iter().find(|w| w.id == window).map_or_else(String::new, |w| w.app.to_string())
    }

    pub fn escape_pressed(&self) -> bool {
        std::mem::take(&mut self.world().escape)
    }

    /// Only what is in `apps` can be opened.
    pub fn what_is(&self, name: &str, _allow_all: bool) -> Result<Thing, Said> {
        match self.world().apps.contains_key(name) {
            true => Ok(Thing::Other(name.to_string())),
            false => Err(glide_core::said!("There’s no app called “{name}” on this PC.", "Det finns inget program som heter ”{name}”.")),
        }
    }

    pub fn meant_another(&self, asked: &str, wants: &str, _allow_all: bool) -> Option<String> {
        self.world().almost.filter(|(said, app)| *said == asked && *app != wants).map(|(_, app)| app.to_string())
    }

    pub fn open(&self, thing: &Thing, stop: &dyn Fn() -> bool, busy: &dyn Fn() -> bool, _say: &dyn Fn(&str)) -> Result<Opened, Said> {
        let Thing::Other(name) = thing else { panic!("{thing:?}") };
        let (takes, window) = self.world().apps[name].clone();
        let was_open = self.world().windows.iter().any(|w| w.id == window.id);
        self.does(format!("open {name}"));
        let began = Instant::now();
        while began.elapsed() < takes || busy() {
            if stop() {
                return Ok(Opened { window: None, was_open, in_front: false, name: None, unfinished: false });
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.world().bring(window.clone());
        let window = self.list_windows(0).into_iter().find(|w| w.hwnd == window.id);
        let world = self.world();
        Ok(Opened { window, was_open, in_front: true, name: world.called.clone(), unfinished: world.splash })
    }

    pub fn hands(&self) -> Hands {
        let world = self.world();
        Hands { pc: self.clone(), presses: world.presses, pointer: world.pointer }
    }

    // What the helper that reads buttons answers.

    /// The only button in the window in front.
    pub fn buttons(&self) -> Vec<UiaControlItem> {
        let takes = self.world().a_look_takes;
        std::thread::sleep(takes);
        vec![UiaControlItem { name: "Spara".into(), role: "button".into(), left: 100.0, top: 100.0, w: 50.0, h: 20.0, x: 125.0, y: 110.0 }]
    }

    pub fn find(&self, words: &str, beside: &str, at: Option<(i32, i32)>, exact: bool) -> Answer {
        let mut world = self.world();
        world.beside = beside.to_string();
        let Some(mut finds) = world.finds.take() else {
            return at.map_or_else(Answer::default, |at| found(How::Name, words, at));
        };
        drop(world);
        let answer = finds(words, at, exact);
        self.world().finds.get_or_insert(finds);
        answer
    }

    pub fn can_be_seen(&self, words: &str, at: (i32, i32), in_the_list: bool) -> Answer {
        let far_away = self.world().in_sight.filter(|_| !in_the_list);
        let answer = far_away.map_or_else(|| self.find(words, "", Some(at), false), |there| found(How::Name, words, there));
        let world = self.world();
        Answer { pane: world.pane.filter(|_| in_the_list), empty: world.empty, ..answer }
    }

    pub fn scroll_to(&self, words: &str, at: (i32, i32), surely: bool, only_in_the_list: bool) -> Answer {
        if only_in_the_list && self.world().elsewhere {
            return Answer::default();
        }
        let Some(happens) = self.world().further_down.remove(words) else { return Answer::default() };
        self.does(format!("{} {words}", if surely { "go to" } else { "show" }));
        let mut world = self.world();
        happens(&mut world);
        Answer { elsewhere: world.elsewhere, ..found(How::Name, words, at) }
    }

    pub fn focus(&self) -> Option<FocusSnapshot> {
        let mut world = self.world();
        world.asked_for_focus += 1;
        if let Some(happens) = world.meanwhile.take() {
            happens(&mut world);
        }
        let window = world.front()?;
        let part = |[left, top, width, height]: [i32; 4]| {
            let [x, w] = [left, width].map(|n| f64::from(n) * 1000.0 / f64::from(SCREENS[0].width));
            let [y, h] = [top, height].map(|n| f64::from(n) * 1000.0 / f64::from(SCREENS[0].height));
            BoxRect { x, y, w, h }
        };
        let rect = world.field_at.map_or(BoxRect { x: 100.0, y: 100.0, w: 800.0, h: 800.0 }, part);
        let field = window.field.map(|(id, _)| FocusField { id: Some(id.into()), rect });
        let writes = window.field.map(|(_, writes)| writes);
        let is = |what: &str| window.field.is_some_and(|(id, _)| id == what);
        Some(FocusSnapshot { window: Some(window.id.to_string()), frame: Some(rect), field, writes, one_line: is("search"), menu: is("menu") })
    }

    pub fn probe(&self, x: i32, y: i32) -> Option<UiaControlItem> {
        let name = self.world().names.get(&(x, y))?.to_string();
        Some(UiaControlItem { name, role: "button".into(), left: 0.0, top: 0.0, w: 1.0, h: 1.0, x: 0.0, y: 0.0 })
    }
}

/// An answer from the helper: a thing that is 80 pixels wide around `at`.
pub fn found(how: How, name: &str, (x, y): (i32, i32)) -> Answer {
    let found = FoundControl { how, name: name.into(), menu: false, row: false, grey: false, on: None, x, y, left: x - 40, top: y - 12, width: 80, height: 24 };
    Answer { found: Some(found), ..Default::default() }
}

/// The same for a box to tick or a switch.
pub fn that_is(on: bool, mut answer: Answer) -> Answer {
    answer.found.iter_mut().for_each(|it| it.on = Some(on));
    answer
}

/// The same for something that can't be clicked yet.
pub fn in_grey(mut answer: Answer) -> Answer {
    answer.found.iter_mut().for_each(|it| it.grey = true);
    answer
}

/// The same for a row that is called something else than what the AI says.
pub fn another_row(name: &str, at: (i32, i32)) -> Answer {
    let mut answer = found(How::Other, name, at);
    answer.found.iter_mut().for_each(|row| row.row = true);
    answer
}

/// What the person does with the mouse and the keys.
pub struct Hands {
    pc: Desktop,
    presses: u64,
    pointer: (i32, i32),
}

impl Hands {
    pub fn forget(&mut self) {
        let mut world = self.pc.world();
        world.pressed = None;
        (self.presses, self.pointer) = (world.presses, world.pointer);
    }

    pub fn used(&mut self) -> Used {
        let world = self.pc.world();
        if world.presses > self.presses {
            return Used::Pressed;
        }
        let moved = (world.pointer.0 - self.pointer.0).abs().max((world.pointer.1 - self.pointer.1).abs()) > 8;
        self.pointer = world.pointer;
        if moved { Used::Moved } else { Used::Nothing }
    }
}
