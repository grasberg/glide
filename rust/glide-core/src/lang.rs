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

/// The same text in both languages, for what both an AI and a person get to know.
/// An AI always gets the English one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    pub english: String,
    pub swedish: String,
}

impl Said {
    /// The text in the language that Glide shows.
    pub fn shown(&self) -> &str {
        if swedish() {
            &self.swedish
        } else {
            &self.english
        }
    }

    /// This and another sentence after it.
    pub fn and(self, more: Said) -> Said {
        let join = |a: String, b: String| format!("{}. {b}", a.trim_end_matches('.'));
        Said { english: join(self.english, more.english), swedish: join(self.swedish, more.swedish) }
    }
}

/// Both texts at once: `said!("Opened {name}", "Öppnade {name}")`.
#[macro_export]
macro_rules! said {
    ($english:literal, $swedish:literal $(, $($arg:tt)*)?) => {
        $crate::lang::Said {
            english: format!($english $(, $($arg)*)?),
            swedish: format!($swedish $(, $($arg)*)?),
        }
    };
}
