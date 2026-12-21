// Part 20: Error/trouble classifier (app/trouble.js `kind` & `googleLocationError`).
use regex::Regex;
use std::sync::OnceLock;

struct TroubleRegexes {
    google_loc: Regex,
    mic: Regex,
    signed_out: Regex,
    chatgpt_limit: Regex,
    api_key: Regex,
    network: Regex,
    limit: Regex,
    download: Regex,
    offline: Regex,
    on_device: Regex,
    slow_model: Regex,
    server: Regex,
}

fn trouble_regexes() -> &'static TroubleRegexes {
    static RE: OnceLock<TroubleRegexes> = OnceLock::new();
    RE.get_or_init(|| TroubleRegexes {
        google_loc: Regex::new(r"(?i)^User location is not supported for the API use\.?$")
            .unwrap(),
        mic: Regex::new(r"(?i)microphone").unwrap(),
        signed_out: Regex::new(r"Sign in with ChatGPT|Codex CLI|launch Codex").unwrap(),
        chatgpt_limit: Regex::new(r"(?i)usage limit|rate limit|quota|limit reached").unwrap(),
        api_key: Regex::new(r"(?i)API key|provider key|\bsk-").unwrap(),
        network: Regex::new(r"(?i)network").unwrap(),
        limit: Regex::new(r"(?i)rate limit|quota|more credits|usage limit").unwrap(),
        download: Regex::new(r"(?i)download").unwrap(),
        offline: Regex::new(
            r"(?i)network|DNS|could not (?:reach|resolve)|timed out|refused|disconnected|lost the connection|fetch failed|connection failed",
        )
        .unwrap(),
        on_device: Regex::new(r"couldn’t start|server").unwrap(),
        slow_model: Regex::new(
            r"^The local model took more than (?:\{seconds\}|\d+) seconds to reply\. Try a smaller model or a shorter request\.$",
        )
        .unwrap(),
        server: Regex::new(r"(?i)Start Ollama|local (?:API|server|model)|Ollama").unwrap(),
    })
}

pub fn google_location_error(reason: &str) -> bool {
    trouble_regexes().google_loc.is_match(reason.trim())
}

pub fn trouble_kind(message: &str, connection: &str) -> &'static str {
    let re = trouble_regexes();
    if re.mic.is_match(message) {
        return "microphone";
    }
    if message.contains("Windows blocked input") {
        return "protected";
    }
    if connection == "chatgpt" {
        if message.starts_with("This ChatGPT model can’t hear you.") {
            return "voiceModel";
        }
        if re.signed_out.is_match(message) {
            return "signedOut";
        }
        if re.chatgpt_limit.is_match(message) {
            return "limit";
        }
    }
    if re.api_key.is_match(message) && !re.network.is_match(message) {
        return "key";
    }
    if re.limit.is_match(message) {
        return "limit";
    }
    if connection == "here" && re.download.is_match(message) {
        return "missing";
    }
    if re.offline.is_match(message) {
        if connection == "here" {
            return "onDevice";
        }
        return if connection == "custom" || connection == "ollama" {
            "server"
        } else {
            "offline"
        };
    }
    if connection == "here" {
        return if re.on_device.is_match(message) {
            "onDevice"
        } else {
            "other"
        };
    }
    if connection == "ollama"
        && message == "Choose an installed Ollama model with vision support."
    {
        return "vision";
    }
    if connection == "ollama" && re.slow_model.is_match(message) {
        return "slowModel";
    }
    if re.server.is_match(message) {
        return "server";
    }
    "other"
}

