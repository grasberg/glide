// Part 18: Browser URL validator (`browserURL`, `sameOrigin`) and browser
// command parser (`browserCommand`) from app/browser/index.js & app/browser-commands.js.
use crate::commands::without_command_prefix;
use crate::controls::clean_name;
use regex::Regex;
use std::sync::OnceLock;
use url::Url;

struct BrowserRegexes {
    bad_url_chars: Regex,
    open_app_only: Regex,
    browser_prefix: Regex,
    close_browser: Regex,
    open_browser: Regex,
    scoped: Regex,
    strip_browser: Regex,
    click: Regex,
    field: Regex,
}

fn browser_regexes() -> &'static BrowserRegexes {
    static RE: OnceLock<BrowserRegexes> = OnceLock::new();
    RE.get_or_init(|| BrowserRegexes {
        bad_url_chars: Regex::new(r"[\s\\\p{Cc}\p{Cf}]").unwrap(),
        open_app_only: Regex::new(r"(?i)^open\s+browser(?:\s+app)?(?:,?\s+please)?[.!?]*$")
            .unwrap(),
        browser_prefix: Regex::new(r"(?i)^(?:(?:open|close)\s+)?browser\b").unwrap(),
        close_browser: Regex::new(r"(?i)^close\s+browser$").unwrap(),
        open_browser: Regex::new(r"(?i)^open\s+browser\s+(.+)$").unwrap(),
        scoped: Regex::new(r"(?is)^browser\s+in\s+([^>]+)>\s*(.+)$").unwrap(),
        strip_browser: Regex::new(r"(?i)^browser\s+").unwrap(),
        click: Regex::new(r"(?i)^click\s+(.+)$").unwrap(),
        field: Regex::new(r"(?is)^(type|select)\s+([^=]+)=(?: )?(.+)$").unwrap(),
    })
}

pub fn browser_url(raw: &str) -> Option<String> {
    if raw.encode_utf16().count() > 4096 {
        return None;
    }
    if browser_regexes().bad_url_chars.is_match(raw) {
        return None;
    }
    if !raw
        .as_bytes()
        .get(..8)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"https://"))
    {
        return None;
    }
    let after = &raw[8..];
    let auth_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..auth_end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let parsed = Url::parse(raw).ok()?;
    if parsed.scheme() == "https"
        && parsed.host_str().is_some_and(|h| !h.is_empty())
        && parsed.username().is_empty()
        && parsed.password().is_none()
    {
        Some(parsed.into())
    } else {
        None
    }
}

pub fn same_origin(raw: &str, origin: &str) -> bool {
    let Some(href) = browser_url(raw) else {
        return false;
    };
    Url::parse(&href)
        .map(|u| u.origin().ascii_serialization() == origin)
        .unwrap_or(false)
}

pub enum BrowserCmd {
    Invalid,
    Close,
    Open(String),
    Click {
        name: String,
        scope: Option<String>,
    },
    Field {
        action: &'static str,
        name: String,
        text: String,
        scope: Option<String>,
    },
}

pub fn browser_command(input: &str) -> Option<BrowserCmd> {
    let raw = without_command_prefix(input.trim_start());
    let value = raw.trim_end();
    let re = browser_regexes();
    if re.open_app_only.is_match(value) || !re.browser_prefix.is_match(value) {
        return None;
    }
    if re.close_browser.is_match(value) {
        return Some(BrowserCmd::Close);
    }
    if let Some(cap) = re.open_browser.captures(value) {
        return Some(match browser_url(&cap[1]) {
            Some(url) => BrowserCmd::Open(url),
            None => BrowserCmd::Invalid,
        });
    }

    let (scope, command_owned): (Option<String>, String) =
        if let Some(cap) = re.scoped.captures(&raw) {
            let s = clean_name(&cap[1]);
            if s.is_empty() {
                return Some(BrowserCmd::Invalid);
            }
            (Some(s), cap[2].to_string())
        } else {
            (None, re.strip_browser.replace(&raw, "").into_owned())
        };

    if let Some(cap) = re.click.captures(command_owned.trim_end()) {
        let name = clean_name(&cap[1]);
        return Some(if name.is_empty() {
            BrowserCmd::Invalid
        } else {
            BrowserCmd::Click { name, scope }
        });
    }

    if let Some(cap) = re.field.captures(&command_owned) {
        let name = clean_name(&cap[2]);
        let is_select = cap[1].eq_ignore_ascii_case("select");
        let text = if is_select {
            clean_name(&cap[3])
        } else {
            cap[3].to_string()
        };
        if !name.is_empty()
            && !text.trim().is_empty()
            && text.encode_utf16().count() <= 5000
            && !text.contains('\0')
            && !text.contains('\r')
        {
            return Some(BrowserCmd::Field {
                action: if is_select { "select" } else { "type" },
                name,
                text,
                scope,
            });
        }
    }
    Some(BrowserCmd::Invalid)
}

