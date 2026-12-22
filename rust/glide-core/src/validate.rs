//! Security-critical action batch validator (`validate_steps`) and one-window
//! scope validator (`scoped_batch_ok`). Always validates the entire batch
//! (1..=8 steps) before any desktop input is allowed to run.

use crate::lang::t;
use crate::commands::{
    is_chord_only, is_known_app, is_safe_app_name, is_valid_unrestricted_app_name, map_app_name_pub,
    normalize_shortcut,
};
use serde::{Deserialize, Serialize};

pub const MAX_STEPS: usize = 8;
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
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub control_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidationError {
    InvalidStepCount(&'static str),
    UnsupportedAction(&'static str),
    UnsupportedApp(&'static str),
    UnsupportedShortcut(&'static str),
    InvalidPosition(&'static str),
    InvalidField(&'static str),
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let msg = match self {
            Self::InvalidStepCount(m)
            | Self::UnsupportedAction(m)
            | Self::UnsupportedApp(m)
            | Self::UnsupportedShortcut(m)
            | Self::InvalidPosition(m)
            | Self::InvalidField(m) => m,
        };
        f.write_str(msg)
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

fn is_valid_control_ref(r: &str) -> bool {
    // Exact format: `c` + 12 lowercase hex chars + `-` + 1..=99
    let Some(rest) = r.strip_prefix('c') else {
        return false;
    };
    let Some((hex, num)) = rest.split_once('-') else {
        return false;
    };
    hex.len() == 12
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && !num.is_empty()
        && num.len() <= 2
        && !num.starts_with('0')
        && num.bytes().all(|b| b.is_ascii_digit())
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
/// Canonicalizes `open` app names, `press` chords, and `switch_screen` indices in place.
pub fn validate_steps(steps: &mut [Step], require_effect: bool) -> Result<(), ValidationError> {
    validate_steps_with_refs(steps, require_effect, false, false)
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
    validate_steps_with_refs(steps, require_effect, allow_all, false)
}

/// Same as `validate_steps_with_options`, optionally allowing single-use `click_control`
/// references issued from the latest UIA control map (`^c[0-9a-f]{12}-[1-9][0-9]?$`).
pub fn validate_steps_with_refs(
    steps: &mut [Step],
    require_effect: bool,
    allow_all: bool,
    allow_click_control: bool,
) -> Result<(), ValidationError> {
    if steps.is_empty() || steps.len() > MAX_STEPS {
        return Err(ValidationError::InvalidStepCount(t("Expected 1–8 actions", "1 till 8 steg behövs")));
    }

    for s in steps.iter_mut() {
        if s.action == "click_control" {
            if !allow_click_control {
                return Err(ValidationError::UnsupportedAction(t("Unsupported action", "Steget stöds inte")));
            }
            let valid_ref = s
                .control_ref
                .as_deref()
                .is_some_and(is_valid_control_ref);
            if !valid_ref {
                return Err(ValidationError::InvalidField(t("Invalid control ref", "Okänd knapp")));
            }
            continue;
        }
        if s.control_ref.is_some() {
            return Err(ValidationError::UnsupportedAction(t("Unsupported action", "Steget stöds inte")));
        }
        if !is_valid_action(&s.action) {
            return Err(ValidationError::UnsupportedAction(t("Unsupported action", "Steget stöds inte")));
        }

        if matches!(s.action.as_str(), "open" | "type" | "press" | "label") {
            let Some(ref text) = s.text else {
                return Err(ValidationError::InvalidField(t("Invalid text", "Texten är ogiltig")));
            };
            let utf16_len = text.encode_utf16().count();
            if utf16_len == 0 || utf16_len > 5000 {
                return Err(ValidationError::InvalidField(t("Invalid text", "Texten är ogiltig")));
            }
            if s.action == "label" && (utf16_len > MAX_LABEL || text.trim().is_empty()) {
                return Err(ValidationError::InvalidField(t("The label is too long", "Etiketten är för lång")));
            }
            if s.action == "open" {
                let name = map_app_name_pub(text);
                let ok = is_known_app(&name)
                    || is_safe_app_name(&name)
                    || (allow_all && is_valid_unrestricted_app_name(&name));
                if !ok {
                    return Err(ValidationError::UnsupportedApp(t("Unsupported app", "Programmet stöds inte")));
                }
                s.text = Some(name);
            } else if s.action == "press" {
                let norm = normalize_shortcut(text);
                let ok = is_chord_only(&norm);
                s.text = Some(norm);
                if !ok {
                    return Err(ValidationError::UnsupportedShortcut(t("Unsupported shortcut", "Kortkommandot stöds inte")));
                }
            }
        }

        if s.action == "switch_screen" {
            if let Some(scr) = s.screen {
                if !(1..=8).contains(&scr) {
                    return Err(ValidationError::InvalidField(t("Invalid screen", "Skärmen finns inte")));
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
                    return Err(ValidationError::InvalidField(t("Invalid screen", "Skärmen finns inte")));
                }
            }
        }

        if s.action == "scroll" {
            let ok = s.dy.is_some_and(|n| is_safe_int(n) && n.abs() <= 3000.0);
            if !ok {
                return Err(ValidationError::InvalidField(t("Invalid scroll amount", "Ogiltig bläddring")));
            }
        }

        if s.action == "record" {
            let ok = s.seconds.is_some_and(|n| (1..=15).contains(&n));
            if !ok {
                return Err(ValidationError::InvalidField(t("Record 1–15 seconds", "Spela in 1–15 sekunder")));
            }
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
                return Err(ValidationError::InvalidPosition(t("Invalid position", "Ogiltig plats")));
            }
        }

        if matches!(s.action.as_str(), "drag" | "arrow") {
            let tx_ok = s.to_x.is_some_and(|n| n.is_finite() && (0.0..=1000.0).contains(&n));
            let ty_ok = s.to_y.is_some_and(|n| n.is_finite() && (0.0..=1000.0).contains(&n));
            if !tx_ok || !ty_ok {
                return Err(ValidationError::InvalidPosition(t("Invalid destination", "Ogiltigt mål")));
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
                    return Err(ValidationError::InvalidPosition(t("Invalid region", "Ogiltigt område")));
                }
                return Err(ValidationError::InvalidField(t("Invalid region", "Ogiltigt område")));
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
                return Err(ValidationError::InvalidField(
                    t("The model sent an invalid response.", "AI:n skickade ett ogiltigt svar."),
                ));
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

        // `click_control` is rejected without active refs and accepted with valid ref format
        let mut cc = vec![Step {
            action: "click_control".into(),
            control_ref: Some("c0123456789ab-7".into()),
            effect: Some("none".into()),
            ..Default::default()
        }];
        assert!(validate_steps(&mut cc, true).is_err());
        assert!(validate_steps_with_refs(&mut cc, true, false, true).is_ok());

        let mut cc_bad = vec![Step {
            action: "click_control".into(),
            control_ref: Some("bad-ref".into()),
            effect: Some("none".into()),
            ..Default::default()
        }];
        assert!(validate_steps_with_refs(&mut cc_bad, true, true, true).is_err());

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
