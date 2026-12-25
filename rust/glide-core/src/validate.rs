//! Security-critical action batch validator (`validate_steps`) and one-window
//! scope validator (`scoped_batch_ok`). Always validates the entire batch
//! (1..=8 steps) before any desktop input is allowed to run.

use crate::lang::Said;
use crate::said;
use crate::commands::{
    is_chord_only, is_known_app, is_safe_app_name, is_valid_unrestricted_app_name, map_app_name_pub,
    normalize_shortcut,
};
use crate::open::web_address;
use serde::{Deserialize, Serialize};

pub const MAX_STEPS: usize = 8;
/// The longest that one step may wait, in seconds.
pub const LONGEST_WAIT: i32 = 30;
/// The longest label Glide draws on the screen.
pub const MAX_LABEL: usize = 200;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Step {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dy: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The words on the thing to click, so Glide can find it by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// When several things have the same words: what stands beside the one that is meant,
    /// such as the name on its row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beside: Option<String>,
    /// The words on the thing to drag something to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_target: Option<String>,
}

/// Why a group of steps can't be used. An AI hears it in English and corrects it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidationError {
    InvalidStepCount(Said),
    UnsupportedAction(Said),
    UnsupportedApp(Said),
    UnsupportedShortcut(Said),
    InvalidPosition(Said),
    InvalidField(Said),
}

impl ValidationError {
    pub fn said(&self) -> &Said {
        match self {
            Self::InvalidStepCount(said)
            | Self::UnsupportedAction(said)
            | Self::UnsupportedApp(said)
            | Self::UnsupportedShortcut(said)
            | Self::InvalidPosition(said)
            | Self::InvalidField(said) => said,
        }
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.said().shown())
    }
}

impl std::error::Error for ValidationError {}

/// Steps that only draw on the screen. They never touch an app.
pub fn draws(action: &str) -> bool {
    matches!(action, "circle" | "box" | "arrow" | "label")
}

fn is_valid_action(a: &str) -> bool {
    draws(a) || matches!(
        a,
        "open"
            | "switch_screen"
            | "move"
            | "click"
            | "double_click"
            | "right_click"
            | "drag"
            | "scroll"
            | "press"
            | "type"
            | "copy_region"
            | "record"
            | "wait"
    )
}

fn is_valid_effect(e: &str) -> bool {
    matches!(
        e,
        "none" | "pay" | "delete" | "run" | "send" | "move" | "agree"
    )
}

#[inline]
fn is_safe_int(v: f64) -> bool {
    v.is_finite() && v.fract() == 0.0 && v.abs() <= 9_007_199_254_740_991.0
}

/// Validate an entire batch of 1..=8 steps before the first action executes.
/// Canonicalizes `press` chords and `switch_screen` indices in place.
pub fn validate_steps(steps: &mut [Step], require_effect: bool) -> Result<(), ValidationError> {
    validate_steps_with_options(steps, require_effect, false)
}

/// Same as `validate_steps`, with optional `allow_all` mode (opt-in user setting in Settings):
/// when `allow_all` is `true`, shell/unrestricted app names are allowed for `open` and a
/// missing `effect` defaults to `"none"`, while structural invariants (1..=8 steps, valid
/// actions, finite 0..1000 coordinates, valid chords) are always preserved.
pub fn validate_steps_with_options(
    steps: &mut [Step],
    require_effect: bool,
    allow_all: bool,
) -> Result<(), ValidationError> {
    if steps.is_empty() || steps.len() > MAX_STEPS {
        return Err(ValidationError::InvalidStepCount(said!("There must be 1 to 8 steps", "Det måste vara 1 till 8 steg")));
    }

    for s in steps.iter_mut() {
        if !is_valid_action(&s.action) {
            return Err(ValidationError::UnsupportedAction(said!("There is no such action", "Steget finns inte")));
        }

        if matches!(s.action.as_str(), "open" | "type" | "press" | "label") {
            let Some(ref text) = s.text else {
                return Err(ValidationError::InvalidField(said!("`text` must have 1 to 5000 characters", "Texten måste ha 1 till 5000 tecken")));
            };
            let utf16_len = text.encode_utf16().count();
            if utf16_len == 0 || utf16_len > 5000 {
                return Err(ValidationError::InvalidField(said!("`text` must have 1 to 5000 characters", "Texten måste ha 1 till 5000 tecken")));
            }
            let bad_ctrl = text.chars().any(|c| {
                c == '\0'
                    || (c.is_control()
                        && !(s.action == "type" && matches!(c, '\n' | '\r' | '\t')))
            });
            if bad_ctrl {
                return Err(ValidationError::InvalidField(said!("`text` contains invalid control characters", "Texten innehåller ogiltiga kontrolltecken")));
            }
            if s.action == "label" && (utf16_len > MAX_LABEL || text.trim().is_empty()) {
                return Err(ValidationError::InvalidField(said!("A label has 1 to {MAX_LABEL} characters", "En etikett har 1 till {MAX_LABEL} tecken")));
            }
            if s.action == "open" {
                // The name stays as it was given: a web address tells large letters
                // from small ones, and people should see the name they said.
                let ok = is_known_app(&map_app_name_pub(text))
                    || is_safe_app_name(text)
                    || web_address(text).is_some()
                    || (allow_all && is_valid_unrestricted_app_name(text));
                if !ok {
                    return Err(ValidationError::UnsupportedApp(said!(
                        "`open` takes the name of an app or a folder, or a web address with https:// in front. It opens no shells and no paths",
                        "Glide öppnar program, mappar och webbadresser, men inte kommandotolkar och sökvägar"
                    )));
                }
                s.text = Some(text.trim().to_string());
            } else if s.action == "press" {
                let norm = normalize_shortcut(text);
                let ok = is_chord_only(&norm);
                s.text = Some(norm);
                if !ok {
                    return Err(ValidationError::UnsupportedShortcut(said!("Those aren’t keys that Glide can press. Use the likes of ctrl+s, alt+f4, enter or tab, one shortcut in each step", "Glide kan inte trycka på de tangenterna")));
                }
            }
        }

        if s.action == "switch_screen" {
            if let Some(scr) = s.screen {
                if !(1..=8).contains(&scr) {
                    return Err(ValidationError::InvalidField(said!("There is no such screen", "Skärmen finns inte")));
                }
            } else if let Some(ref txt) = s.text {
                let clean = txt.trim().to_lowercase();
                if clean.len() == 1 && (b'1'..=b'8').contains(&clean.as_bytes()[0]) {
                    s.screen = Some((clean.as_bytes()[0] - b'0') as i32);
                } else if matches!(clean.as_str(), "main" | "primary" | "first") {
                    s.screen = Some(1);
                } else if clean == "second" {
                    s.screen = Some(2);
                } else if matches!(clean.as_str(), "next" | "other" | "") {
                    s.text = Some("next".to_string());
                } else {
                    return Err(ValidationError::InvalidField(said!("There is no such screen", "Skärmen finns inte")));
                }
            }
        }

        if s.action == "scroll" {
            let to_some_words = s.target.as_deref().is_some_and(|words| !words.trim().is_empty());
            let ok = s.dy.map_or(to_some_words, |n| is_safe_int(n) && n.abs() <= 3000.0);
            if !ok {
                return Err(ValidationError::InvalidField(said!("`dy` must be a whole number from -3000 to 3000. To scroll to some words, use `scroll_to` with the words in `target`", "Glide kan inte bläddra så långt")));
            }
        }

        if s.action == "record" {
            let ok = s.seconds.is_some_and(|n| (1..=15).contains(&n));
            if !ok {
                return Err(ValidationError::InvalidField(said!("Record 1–15 seconds", "Spela in 1–15 sekunder")));
            }
        }

        if s.action == "wait" && s.seconds.is_some_and(|n| !(1..=LONGEST_WAIT).contains(&n)) {
            return Err(ValidationError::InvalidField(said!("`seconds` must be 1 to {LONGEST_WAIT}", "Vänta 1–{LONGEST_WAIT} sekunder")));
        }

        let x_present = s.x.is_some();
        let y_present = s.y.is_some();
        let mut x_num = 0.0;
        let mut y_num = 0.0;
        if draws(&s.action)
            || matches!(s.action.as_str(), "move" | "drag" | "copy_region")
            || x_present
            || y_present
        {
            let x_ok = s.x.is_some_and(|n| {
                x_num = n;
                n.is_finite() && (0.0..=1000.0).contains(&n)
            });
            let y_ok = s.y.is_some_and(|n| {
                y_num = n;
                n.is_finite() && (0.0..=1000.0).contains(&n)
            });
            if !x_ok || !y_ok {
                return Err(ValidationError::InvalidPosition(said!("`x` and `y` must both be given, from 0 to 1000", "Platsen är utanför skärmen")));
            }
        }

        if matches!(s.action.as_str(), "drag" | "arrow") {
            let tx_ok = s.to_x.is_some_and(|n| n.is_finite() && (0.0..=1000.0).contains(&n));
            let ty_ok = s.to_y.is_some_and(|n| n.is_finite() && (0.0..=1000.0).contains(&n));
            if !tx_ok || !ty_ok {
                return Err(ValidationError::InvalidPosition(said!("`to_x` and `to_y` must both be given, from 0 to 1000", "Målet är utanför skärmen")));
            }
        }

        if matches!(s.action.as_str(), "circle" | "box" | "copy_region") {
            let w_missing = s.w.is_none();
            let h_missing = s.h.is_none();
            let mut w_num = 0.0;
            let mut h_num = 0.0;
            let w_ok = s.w.is_some_and(|n| {
                w_num = n;
                n.is_finite() && n > 0.0
            });
            let h_ok = s.h.is_some_and(|n| {
                h_num = n;
                n.is_finite() && n > 0.0
            });
            if !w_ok || !h_ok || x_num + w_num > 1000.0 || y_num + h_num > 1000.0 {
                if s.action == "copy_region" && (w_missing || h_missing) {
                    return Err(ValidationError::InvalidPosition(said!("`w` and `h` must be more than 0, and all of it on the screen", "Området är utanför skärmen")));
                }
                return Err(ValidationError::InvalidField(said!("`w` and `h` must be more than 0, and all of it on the screen", "Området är utanför skärmen")));
            }
        }
    }

    if require_effect {
        for s in steps.iter_mut() {
            if allow_all && s.effect.is_none() {
                s.effect = Some("none".into());
            }
            let ok = s.effect.as_deref().is_some_and(is_valid_effect);
            if !ok {
                return Err(ValidationError::InvalidField(said!(
                    "`effect` must be none, pay, delete, run, send, move or agree",
                    "AI:n skickade ett ogiltigt svar"
                )));
            }
        }
    }

    Ok(())
}

fn is_scoped_press(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "tab"
            | "shift+tab"
            | "left"
            | "right"
            | "up"
            | "down"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "enter"
            | "escape"
    )
}

pub fn scoped_batch_ok(steps: &[Step]) -> bool {
    steps.iter().all(|s| match s.action.as_str() {
        a if draws(a) => true,
        "wait" => true,
        "click" => {
            s.x.is_some_and(|n| n.is_finite()) && s.y.is_some_and(|n| n.is_finite())
        }
        "type" => s
            .text
            .as_deref()
            .is_some_and(|txt| !txt.chars().any(|c| c.is_control())),
        "press" => s.text.as_deref().is_some_and(is_scoped_press),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_canonicalizes_and_rejects_bad_batches() {
        let mut ok = vec![
            Step {
                action: "open".into(),
                text: Some("Notepad".into()),
                effect: Some("none".into()),
                ..Default::default()
            },
            Step {
                action: "press".into(),
                text: Some("Ctrl+C".into()),
                effect: Some("none".into()),
                ..Default::default()
            },
        ];
        assert!(validate_steps(&mut ok, true).is_ok());
        assert_eq!(ok[1].text.as_deref(), Some("ctrl+c"));

        let mut custom_app = vec![Step {
            action: "open".into(),
            text: Some("Discord".into()),
            effect: Some("none".into()),
            ..Default::default()
        }];
        assert!(validate_steps(&mut custom_app, true).is_ok());

        let mut bad_app = vec![Step {
            action: "open".into(),
            text: Some("powershell.exe".into()),
            effect: Some("run".into()),
            ..Default::default()
        }];
        assert!(matches!(
            validate_steps(&mut bad_app, true),
            Err(ValidationError::UnsupportedApp(_))
        ));

        let mut bad_path = vec![Step {
            action: "open".into(),
            text: Some(r"C:\Windows\System32\cmd.exe".into()),
            effect: Some("run".into()),
            ..Default::default()
        }];
        assert!(matches!(
            validate_steps(&mut bad_path, true),
            Err(ValidationError::UnsupportedApp(_))
        ));

        let mut missing_effect = vec![Step {
            action: "click".into(),
            x: Some(500.0),
            y: Some(500.0),
            ..Default::default()
        }];
        assert!(validate_steps(&mut missing_effect, true).is_err());
        assert!(validate_steps(&mut missing_effect, false).is_ok());

        // Opt-in `allow_all` permits opening shells/paths and defaults missing effect to "none"
        let mut allowed_shell = vec![Step {
            action: "open".into(),
            text: Some("powershell.exe".into()),
            effect: None,
            ..Default::default()
        }];
        assert!(validate_steps_with_options(&mut allowed_shell, true, true).is_ok());
        assert_eq!(allowed_shell[0].effect.as_deref(), Some("none"));

        // `drag` requires finite 0..=1000 start and destination coords
        let mut drag_ok = vec![Step {
            action: "drag".into(),
            x: Some(100.0),
            y: Some(200.0),
            to_x: Some(600.0),
            to_y: Some(500.0),
            effect: Some("move".into()),
            ..Default::default()
        }];
        assert!(validate_steps(&mut drag_ok, true).is_ok());

        let mut drag_bad = vec![Step {
            action: "drag".into(),
            x: Some(100.0),
            y: Some(200.0),
            to_x: Some(1200.0),
            to_y: Some(500.0),
            effect: Some("move".into()),
            ..Default::default()
        }];
        assert!(validate_steps(&mut drag_bad, true).is_err());
    }

    /// How far it is to some words, only Glide knows.
    #[test]
    fn a_scroll_needs_a_length_or_some_words() {
        let ok = |dy: Option<f64>, target: Option<&str>| {
            let step = Step { action: "scroll".into(), dy, target: target.map(Into::into), effect: Some("none".into()), ..Default::default() };
            validate_steps(&mut [step], true).is_ok()
        };
        assert!(ok(Some(-600.0), None) && ok(None, Some("Örebro")) && ok(Some(300.0), Some("Örebro")));
        assert!(!ok(None, None) && !ok(None, Some(" ")) && !ok(Some(9000.0), Some("Örebro")));
    }

    /// “Stoppa musiken” and “höj volymen”. An AI has many names for those keys.
    #[test]
    fn the_keys_for_sound_can_be_pressed() {
        for (name, key) in [
            ("Volume Up", "volumeup"), ("audio_volume_down", "volumedown"), ("VolumeMute", "mute"), ("play/pause", "playpause"),
            ("MediaTrackNext", "nexttrack"), ("previous track", "prevtrack"), ("media_stop", "mediastop"),
        ] {
            let mut steps = [Step { action: "press".into(), text: Some(name.into()), effect: Some("none".into()), ..Default::default() }];
            assert!(validate_steps(&mut steps, true).is_ok(), "{name}");
            assert_eq!(steps[0].text.as_deref(), Some(key), "{name}");
        }
        // These are words on buttons, and which key is meant is a guess.
        for word in ["next", "play", "stop", "volume"] {
            let mut steps = [Step { action: "press".into(), text: Some(word.into()), effect: Some("none".into()), ..Default::default() }];
            assert!(validate_steps(&mut steps, true).is_err(), "{word}");
        }
    }

    #[test]
    fn what_is_opened_keeps_its_name() {
        let checked = |text: &str, allow_all: bool| {
            let mut steps = [Step { action: "open".into(), text: Some(text.into()), ..Default::default() }];
            validate_steps_with_options(&mut steps, false, allow_all).ok()?;
            steps[0].text.clone()
        };
        for kept in ["Kalkylatorn", "https://youtu.be/dQw4w9WgXcQ", "linear.app", "docs.google.com/document/d/1AbC", "Visual Studio Code"] {
            assert_eq!(checked(kept, false).as_deref(), Some(kept));
        }
        assert_eq!(checked(" Spotify ", false).as_deref(), Some("Spotify"));
        assert!(checked("youtube.com/results?search_query=don't stop me now", false).is_some());
        for (not, unless_allowed) in [("powershell", true), ("wt", true), (r"C:\x.exe", true), ("https://a:b@c.se", true), ("  ", false)] {
            assert_eq!(checked(not, false), None, "{not}");
            assert_eq!(checked(not, true).is_some(), unless_allowed, "{not}");
        }
        let wait = |seconds| validate_steps(&mut [Step { action: "wait".into(), seconds, ..Default::default() }], false).is_ok();
        assert!(wait(None) && wait(Some(30)) && !wait(Some(31)) && !wait(Some(0)));
    }

    #[test]
    fn drawings_stay_on_the_screen() {
        let ok = |step: Step| validate_steps(&mut [Step { effect: Some("none".into()), ..step }], true).is_ok();
        let area = |action: &str, x: f64, w: f64| Step {
            action: action.into(),
            x: Some(x),
            y: Some(10.0),
            w: Some(w),
            h: Some(20.0),
            ..Default::default()
        };
        for action in ["circle", "box"] {
            assert!(ok(area(action, 900.0, 100.0)));
            assert!(!ok(area(action, 900.0, 101.0)));
            assert!(!ok(area(action, 900.0, 0.0)));
            assert!(!ok(Step { w: None, ..area(action, 1.0, 1.0) }));
        }
        let arrow = |to_x: Option<f64>| Step {
            action: "arrow".into(),
            x: Some(500.0),
            y: Some(500.0),
            to_x,
            to_y: Some(0.0),
            ..Default::default()
        };
        assert!(ok(arrow(Some(20.0))), "an arrow can point up and to the left");
        assert!(!ok(arrow(Some(-1.0))));
        assert!(!ok(arrow(None)));
        let label = |text: &str| Step {
            action: "label".into(),
            x: Some(5.0),
            y: Some(5.0),
            text: Some(text.into()),
            ..Default::default()
        };
        assert!(ok(label("Här")));
        assert!(!ok(label("  ")));
        assert!(!ok(label(&"x".repeat(MAX_LABEL + 1))));
        assert!(!ok(Step { x: None, ..label("Här") }));
    }
}
