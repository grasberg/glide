//! The PC as Glide works on it: its screens, its windows, the mouse and the keys.
//! A test gets a made-up one and never touches the real.

#[cfg(test)]
pub use crate::made_up::{Desktop, Hands};
#[cfg(not(test))]
pub use glide_core::system::Hands;

#[cfg(not(test))]
use glide_core::{imgcodec::DecodedRgb, look::*, open::*, system::*};
#[cfg(not(test))]
use std::time::Duration;

/// The real one.
#[cfg(not(test))]
#[derive(Clone, Default)]
pub struct Desktop;

#[cfg(not(test))]
macro_rules! passes_on {
    ($($from:ident::$name:ident($($arg:ident: $kind:ty),*) $(-> $answer:ty)?;)*) => {
        impl Desktop {
            $(pub fn $name(&self, $($arg: $kind),*) $(-> $answer)? {
                glide_core::$from::$name($($arg),*)
            })*
        }
    };
}

#[cfg(not(test))]
type Tried<T> = Result<T, &'static str>;

#[cfg(not(test))]
passes_on! {
    system::enum_monitors() -> Vec<MonitorRect>;
    system::monitor_scale(mon: MonitorRect) -> f32;
    system::monitor_at(x: i32, y: i32) -> Option<MonitorRect>;
    system::monitor_for_window(window: u64) -> Option<MonitorRect>;
    system::is_desktop(window: u64) -> bool;
    system::see_monitor(mon: MonitorRect) -> Tried<Seen>;
    system::look_closer(mon: MonitorRect, area: Area) -> Option<DecodedRgb>;
    system::glance_at(mon: MonitorRect) -> Option<Glance>;
    system::patch_at(x: i32, y: i32) -> Option<Patch>;
    system::strip_at(mon: MonitorRect, x: i32) -> Option<Strip>;
    system::copy_region_to_clipboard(mon: MonitorRect, x: f64, y: f64, w: f64, h: f64) -> Tried<()>;
    system::times_copied() -> u32;
    system::active_window() -> u64;
    system::active_window_pid() -> u32;
    system::window_at(x: i32, y: i32) -> u64;
    system::in_front(window: u64) -> bool;
    system::root_owner(window: u64) -> u64;
    system::lies_on(window: u64, screen: usize) -> bool;
    system::shows_desktop(screen: usize) -> bool;
    system::is_shown(window: u64) -> bool;
    system::program_of(window: u64) -> String;
    system::bring_forward(window: u64, stop: &dyn Fn() -> bool) -> bool;
    system::list_windows(but_of: u32) -> Vec<WindowInfo>;
    system::is_taskbar_window(window: u64) -> bool;
    system::is_asking_permission() -> bool;
    system::out_of_reach(window: u64) -> bool;
    system::middle_of(window: u64) -> Option<(i32, i32)>;
    system::front_app() -> Option<FrontApp>;
    system::app_of(window: u64) -> Option<FrontApp>;
    system::wait_for_keys(patience: Duration, stop: &dyn Fn() -> bool);
    system::wait_for_free_keys(patience: Duration, stop: &dyn Fn() -> bool);
    system::cursor_pixels() -> Tried<(i32, i32)>;
    system::move_cursor(x: i32, y: i32) -> Tried<()>;
    system::let_through(places: &[(i32, i32)]) -> LetThrough;
    system::send_click(x: i32, y: i32, right: bool, count: usize, rest: Duration, ready: &mut dyn FnMut() -> bool) -> Tried<Clicked>;
    system::send_drag(from: (i32, i32), to: (i32, i32), time: Duration, stop: &dyn Fn() -> bool, on_frame: &mut dyn FnMut(i32, i32)) -> Tried<()>;
    system::send_scroll(dy: i32, stop: &dyn Fn() -> bool);
    system::send_chord(keys: &str) -> Tried<()>;
    system::is_a_page() -> bool;
    system::type_text(text: &str, pause: Duration, ends: &mut dyn FnMut() -> bool) -> (usize, Tried<()>);
    system::clicks_count() -> u64;
    system::holds_something() -> bool;
    system::notice_presses();
    system::just_pressed() -> bool;
    system::escape_pressed() -> bool;
    open::what_is(name: &str, allow_all: bool) -> Result<Thing, glide_core::lang::Said>;
    open::meant_another(asked: &str, wants: &str, allow_all: bool) -> Option<String>;
}

#[cfg(not(test))]
impl Desktop {
    pub fn hands(&self) -> Hands {
        Hands::watch()
    }

    pub fn open(&self, thing: &Thing, stop: &dyn Fn() -> bool, busy: &dyn Fn() -> bool, say: &dyn Fn(&str)) -> Result<Opened, glide_core::lang::Said> {
        glide_core::open::open(thing, std::process::id(), stop, busy, say)
    }
}
