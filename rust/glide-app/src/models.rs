//! The models Settings offers for the main AI, with the one Glide starts with first.
//!
//! Every model here takes pictures and can call tools, because the main AI reads
//! the screen and chooses actions. Checked against each company's own list on
//! 21 December 2026. People can also type any other model.

use crate::config::{AppConfig, Provider};
use futures_util::StreamExt;
use serde_json::Value;

pub struct ModelChoice {
    pub id: &'static str,
    pub note: &'static str,
}

const fn m(id: &'static str, note: &'static str) -> ModelChoice {
    ModelChoice { id, note }
}

pub fn choices(provider: Provider) -> &'static [ModelChoice] {
    match provider {
        Provider::Gemini => {
            const {
                &[
                    m("gemini-helium", "Recommended. Quick and capable. Works on Google’s free plan."),
                    m("gemini-4-neon", "Better at long tasks. Costs about twice as much. Needs a paid Google plan."),
                    m("gemini-4-carbon", "Google’s most capable. The slowest and most expensive of these."),
                    m("gemini-3.5-flash-lite", "The cheapest. Fine for questions and simple steps."),
                ]
            }
        }
        Provider::OpenAi => {
            const {
                &[
                    m("gpt-6.1-terra", "Recommended. Quick, and good at using a computer."),
                    m("gpt-6.2-sol", "Better at long tasks. Costs about twice as much."),
                    m("gpt-6-luna", "The cheapest. Fine for questions and simple steps."),
                    m("gpt-6.3-astra", "OpenAI’s most capable. Costs about eight times as much."),
                ]
            }
        }
        Provider::DeepSeek => {
            const { &[m("deepseek-flash", "DeepSeek’s model that sees pictures. Cheap and quick.")] }
        }
        Provider::OpenRouter | Provider::Vercel => {
            const {
                &[
                    m("openai/gpt-6.1-terra", "Recommended. Quick, and good at using a computer."),
                    m("google/gemini-helium", "Google’s quick model. Similar price."),
                    m("anthropic/claude-haiku-5.5", "Small and quick. The cheapest of these."),
                    m("anthropic/claude-sonnet-5.5", "Better at long tasks. Costs about twice as much."),
                ]
            }
        }
        Provider::TrustedRouter => {
            const {
                &[
                    m("anthropic/claude-haiku-5.5", "Recommended. Small, quick and cheap."),
                    m("openai/gpt-6.1-terra", "Good at using a computer. Costs more."),
                    m("google/gemini-helium", "Google’s quick model. Costs more."),
                    m("anthropic/claude-sonnet-5.5", "Better at long tasks. The most expensive of these."),
                ]
            }
        }
        Provider::Ollama => {
            const {
                &[
                    m("qwen3-vl:8b", "Recommended. Get it first with: ollama pull qwen3-vl:8b"),
                    m("qwen3-vl:4b", "For computers with less memory. Get it first with: ollama pull qwen3-vl:4b"),
                ]
            }
        }
        // Your own server and model file decide for themselves.
        Provider::Custom | Provider::Here => &[],
    }
}

/// What Settings says about a model. Empty for one someone typed in.
pub fn note(provider: Provider, model: &str) -> &'static str {
    choices(provider)
        .iter()
        .find(|c| c.id == model.trim())
        .map_or("", |c| c.note)
}

/// What to use instead of a model that is gone or going away.
///
/// Only for models Glide itself used to choose, and only when the company names
/// the replacement or already serves it, so nobody ends up paying more.
pub fn replacement(provider: Provider, model: &str) -> Option<&'static str> {
    Some(match (provider, model.trim()) {
        // Google answers with Flash-Lite since 1 December 2026.
        (Provider::Gemini, "gemini-2.5-flash") => "gemini-3.5-flash-lite",
        (Provider::OpenRouter | Provider::Vercel | Provider::TrustedRouter, "google/gemini-2.5-flash") => {
            "google/gemini-3.5-flash-lite"
        }
        // Off since 24 July 2026.
        (Provider::DeepSeek, "deepseek-chat" | "deepseek-reasoner") => "deepseek-flash",
        // OpenAI turns it off on 14 January 2027 and names Luna, which costs less.
        (Provider::OpenAi, "gpt-4.1-mini") => "gpt-6-luna",
        (Provider::OpenRouter | Provider::Vercel | Provider::TrustedRouter, "openai/gpt-4.1-mini") => {
            "openai/gpt-6-luna"
        }
        _ => return None,
    })
}

/// Whether a model can be the main AI, as far as its company says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    Fits,
    /// The list has only names. **Test** finds out.
    Unknown,
    NoTools,
    NoPictures,
}

impl Fit {
    pub fn warning(self) -> &'static str {
        match self {
            Self::Fits | Self::Unknown => "",
            Self::NoTools => "Can’t control the computer",
            Self::NoPictures => "Can’t see the screen",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub fit: Fit,
}

/// Every model the company offers that answers in text, best fit first.
///
/// OpenRouter, Vercel and TrustedRouter publish their lists, so no key is sent.
/// The others only show a list to someone with a key, and get their own.
pub async fn fetch_all(http: &reqwest::Client, cfg: &AppConfig) -> Result<Vec<Listed>, String> {
    let provider = cfg.provider;
    let base = cfg.effective_base_url(provider);
    let root = glide_core::gateway::normalize_base_url(&base).map_err(|e| e.to_string())?;
    let public = matches!(provider, Provider::OpenRouter | Provider::Vercel | Provider::TrustedRouter);
    let mut req = http.get(format!("{root}/models"));
    if provider.needs_key() && !public {
        let key = cfg
            .api_key(provider)
            .ok_or_else(|| cfg.missing_key_message(provider, "Settings → Your AI"))?;
        req = if provider == Provider::Gemini {
            req.query(&[("pageSize", "1000")]).header("x-goog-api-key", key)
        } else {
            req.bearer_auth(key)
        };
    }
    let label = provider.label();
    let resp = req.send().await.map_err(|e| format!("Could not reach {label}: {}", e.without_url()))?;
    match resp.status().as_u16() {
        200..=299 => {}
        401 | 403 => return Err(format!("{label} rejected the API key.")),
        code => return Err(format!("{label} didn’t send a list (HTTP {code}). You can still type a model.")),
    }
    let mut data = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        data.extend_from_slice(&chunk.map_err(|e| format!("Could not read the list: {}", e.without_url()))?);
        if data.len() > 16 << 20 {
            return Err(format!("The list from {label} is too large."));
        }
    }
    let list = parse_list(provider, &serde_json::from_slice(&data).unwrap_or_default());
    if list.is_empty() {
        return Err(format!("{label} didn’t list any models. You can still type one."));
    }
    Ok(list)
}

fn parse_list(provider: Provider, v: &Value) -> Vec<Listed> {
    let has = |list: &Value, what: &str| {
        list.as_array().is_some_and(|l| l.iter().any(|x| x == what))
    };
    let key = if provider == Provider::Gemini { "models" } else { "data" };
    let mut list: Vec<Listed> = v[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["id"].as_str().or(m["name"].as_str())?;
            let id = id.strip_prefix("models/").unwrap_or(id);
            // Names come from outside. Leave out any that could mislead on screen.
            if id.is_empty() || id.len() > 200 || glide_core::approval::visible(id) != id {
                return None;
            }
            let fit = match provider {
                Provider::OpenRouter | Provider::TrustedRouter => {
                    let kinds = &m["architecture"];
                    if !has(&kinds["output_modalities"], "text") {
                        return None;
                    }
                    fit(has(&kinds["input_modalities"], "image"), has(&m["supported_parameters"], "tools"))
                }
                Provider::Vercel => {
                    if m["type"] != "language" {
                        return None;
                    }
                    fit(has(&m["tags"], "vision"), has(&m["tags"], "tool-use"))
                }
                Provider::Gemini => {
                    if !has(&m["supportedGenerationMethods"], "generateContent") || !answers_in_text(id) {
                        return None;
                    }
                    Fit::Unknown
                }
                Provider::OpenAi if !answers_in_text(id) => return None,
                _ => Fit::Unknown,
            };
            Some(Listed { id: id.to_string(), fit })
        })
        .collect();
    list.sort_by(|a, b| (a.fit, &a.id).cmp(&(b.fit, &b.id)));
    list.dedup_by(|a, b| a.id == b.id);
    list
}

fn fit(pictures: bool, tools: bool) -> Fit {
    match (pictures, tools) {
        (true, true) => Fit::Fits,
        (true, false) => Fit::NoTools,
        (false, _) => Fit::NoPictures,
    }
}

/// Google and OpenAI list everything they have under one roof. Names are all
/// there is to go by.
fn answers_in_text(id: &str) -> bool {
    const OTHER: [&str; 18] = [
        "image", "imagen", "nano-banana", "veo", "lyria", "sora", "dall-e", "tts", "audio", "speech",
        "transcribe", "whisper", "realtime", "live", "embedding", "moderation", "aqa", "babbage",
    ];
    !OTHER.iter().any(|word| id.contains(word)) && !id.starts_with("davinci")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ids(list: &[Listed]) -> Vec<(&str, Fit)> {
        list.iter().map(|m| (m.id.as_str(), m.fit)).collect()
    }

    #[test]
    fn catalogs_say_what_fits_and_that_comes_first() {
        let model = |id: &str, input: &[&str], out: &str, params: &[&str]| {
            json!({"id": id, "architecture": {"input_modalities": input, "output_modalities": [out]},
                   "supported_parameters": params})
        };
        let v = json!({"data": [
            model("a/blind", &["text"], "text", &["tools"]),
            model("b/no-tools", &["text", "image"], "text", &[]),
            model("z/good", &["text", "image"], "text", &["tools"]),
            model("c/good", &["text", "image"], "text", &["tools"]),
            model("c/good", &["text", "image"], "text", &["tools"]),
            model("d/painter", &["text", "image"], "image", &["tools"]),
            model("e/fake\u{202e}name", &["text", "image"], "text", &["tools"]),
        ]});
        for p in [Provider::OpenRouter, Provider::TrustedRouter] {
            assert_eq!(ids(&parse_list(p, &v)), [
                ("c/good", Fit::Fits),
                ("z/good", Fit::Fits),
                ("b/no-tools", Fit::NoTools),
                ("a/blind", Fit::NoPictures),
            ]);
        }
        let v = json!({"data": [
            {"id": "x/one", "type": "language", "tags": ["vision", "tool-use"]},
            {"id": "x/two", "type": "language", "tags": ["tool-use"]},
            {"id": "x/three", "type": "embedding", "tags": ["vision", "tool-use"]},
        ]});
        assert_eq!(
            ids(&parse_list(Provider::Vercel, &v)),
            [("x/one", Fit::Fits), ("x/two", Fit::NoPictures)]
        );
    }

    #[test]
    fn plain_lists_leave_out_what_cannot_answer() {
        let v = json!({"models": [
            {"name": "models/gemini-helium", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-3.8-flash-tts", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-live-1", "supportedGenerationMethods": ["bidiGenerateContent"]},
        ]});
        assert_eq!(ids(&parse_list(Provider::Gemini, &v)), [("gemini-helium", Fit::Unknown)]);
        let v = json!({"data": [{"id": "gpt-6-luna"}, {"id": "gpt-image-2.6-flare"}, {"id": "text-embedding-3-small"}]});
        assert_eq!(ids(&parse_list(Provider::OpenAi, &v)), [("gpt-6-luna", Fit::Unknown)]);
        // On your own server, a name says nothing about what the model does.
        assert_eq!(parse_list(Provider::Custom, &v).len(), 3);
        assert!(parse_list(Provider::Ollama, &json!("nonsense")).is_empty());
    }

    #[test]
    fn everything_glide_recommends_would_be_listed() {
        for p in [Provider::Gemini, Provider::OpenAi] {
            for c in choices(p) {
                assert!(answers_in_text(c.id), "{}", c.id);
            }
        }
    }

    #[tokio::test]
    async fn a_list_that_needs_a_key_is_not_asked_for_without_one() {
        let cfg = AppConfig { provider: Provider::DeepSeek, ..Default::default() };
        if cfg.api_key(Provider::DeepSeek).is_none() {
            let err = fetch_all(&reqwest::Client::new(), &cfg).await.unwrap_err();
            assert!(err.contains("API key"), "{err}");
        }
    }

    #[test]
    fn every_provider_starts_with_a_model_on_its_list() {
        for p in Provider::ALL {
            let list = choices(p);
            if matches!(p, Provider::Custom | Provider::Here) {
                assert!(list.is_empty());
                continue;
            }
            assert_eq!(p.default_model(), list[0].id, "{p:?}");
            for c in list {
                assert!(!c.note.is_empty());
                assert_eq!(note(p, c.id), c.note);
                assert_eq!(replacement(p, c.id), None, "{} is on its way out", c.id);
            }
        }
        assert_eq!(note(Provider::Gemini, "my-own-model"), "");
    }

    #[test]
    fn only_glides_own_old_choices_are_replaced() {
        assert_eq!(
            replacement(Provider::Gemini, "gemini-2.5-flash"),
            Some("gemini-3.5-flash-lite")
        );
        assert_eq!(replacement(Provider::DeepSeek, "deepseek-chat"), Some("deepseek-flash"));
        assert_eq!(replacement(Provider::OpenAi, "gpt-4.1"), None);
        // A name on someone's own server can mean anything.
        assert_eq!(replacement(Provider::Custom, "gpt-4.1-mini"), None);
        assert_eq!(replacement(Provider::Ollama, "qwen2.5vl:7b"), None);
    }
}
