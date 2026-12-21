//! The language of everything Glide shows. Both texts stand side by side in the
//! code, so neither can be forgotten: `t("Stop", "Stopp")`.

use std::sync::atomic::{AtomicBool, Ordering};

static SWEDISH: AtomicBool = AtomicBool::new(false);

pub fn set_swedish(on: bool) {
    SWEDISH.store(on, Ordering::Relaxed);
}

pub fn swedish() -> bool {
    SWEDISH.load(Ordering::Relaxed)
}

/// The English or the Swedish text.
pub fn t(english: &'static str, swedish_text: &'static str) -> &'static str {
    if swedish() {
        swedish_text
    } else {
        english
    }
}

/// `format!` with an English and a Swedish text.
#[macro_export]
macro_rules! tf {
    ($english:literal, $swedish:literal $(, $($arg:tt)*)?) => {
        if $crate::lang::swedish() {
            format!($swedish $(, $($arg)*)?)
        } else {
            format!($english $(, $($arg)*)?)
        }
    };
}
