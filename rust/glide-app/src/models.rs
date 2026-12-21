//! The models Settings offers for the main AI, with the one Glide starts with first.
//!
//! Every model here takes pictures and can call tools, because the main AI reads
//! the screen and chooses actions. Checked against each company's own list on
//! 21 December 2026. People can also type any other model.

use glide_core::lang::t;
use glide_core::tf;
use crate::config::{AppConfig, Provider};
use futures_util::StreamExt;
use serde_json::Value;

pub struct ModelChoice {
    pub id: &'static str,
    pub note: &'static str,
    pub note_sv: &'static str,
}

const fn m(id: &'static str, note: &'static str, note_sv: &'static str) -> ModelChoice {
    ModelChoice { id, note, note_sv }
}

pub fn choices(provider: Provider) -> &'static [ModelChoice] {
    match provider {
        Provider::Gemini => {
            const {
                &[
                    m("gemini-helium", "Recommended. Quick and capable. Works on Google’s free plan.", "Rekommenderas. Snabb och duktig. Fungerar med Googles gratisplan."),
                    m("gemini-4-neon", "Better at long tasks. Costs about twice as much. Needs a paid Google plan.", "Bättre på långa uppgifter. Kostar ungefär dubbelt så mycket. Kräver betalplan hos Google."),
                    m("gemini-4-carbon", "Google’s most capable. The slowest and most expensive of these.", "Googles mest avancerade. Långsammast och dyrast av de här."),
                    m("gemini-3.5-flash-lite", "The cheapest. Fine for questions and simple steps.", "Billigast. Räcker för frågor och enkla steg."),
                ]
            }
        }
        Provider::OpenAi => {
            const {
                &[
                    m("gpt-6.1-terra", "Recommended. Quick, and good at using a computer.", "Rekommenderas. Snabb och bra på att använda en dator."),
                    m("gpt-6.2-sol", "Better at long tasks. Costs about twice as much.", "Bättre på långa uppgifter. Kostar ungefär dubbelt så mycket."),
                    m("gpt-6-luna", "The cheapest. Fine for questions and simple steps.", "Billigast. Räcker för frågor och enkla steg."),
                    m("gpt-6.3-astra", "OpenAI’s most capable. Costs about eight times as much.", "OpenAI:s mest avancerade. Kostar ungefär åtta gånger så mycket."),
                ]
            }
        }
        Provider::Claude => {
            const {
                &[
                    m("claude-opus-5-6", "Recommended. Good at using a computer.", "Rekommenderas. Bra på att använda en dator."),
                    m("claude-sonnet-5-6", "Quicker. Costs half as much.", "Snabbare. Kostar hälften så mycket."),
                    m("claude-haiku-5-5", "The quickest and cheapest. Fine for questions and simple steps.", "Snabbast och billigast. Räcker för frågor och enkla steg."),
                    m("claude-fable-5-2", "Anthropic’s most capable. Costs twice as much.", "Anthropics mest avancerade. Kostar dubbelt så mycket."),
                ]
            }
        }
        Provider::OpenRouter => {
            const {
                &[
                    m("openai/gpt-6.1-terra", "Recommended. Quick, and good at using a computer.", "Rekommenderas. Snabb och bra på att använda en dator."),
                    m("google/gemini-helium", "Google’s quick model. Similar price.", "Googles snabba modell. Ungefär samma pris."),
                    m("anthropic/claude-haiku-5.5", "Small and quick. The cheapest of these.", "Liten och snabb. Billigast av de här."),
                    m("anthropic/claude-sonnet-5.6", "Better at long tasks. Costs about twice as much.", "Bättre på långa uppgifter. Kostar ungefär dubbelt så mycket."),
                ]
            }
        }
    }
}

/// What Settings says about a model. Empty for one someone typed in.
pub fn note(provider: Provider, model: &str) -> &'static str {
    choices(provider)
        .iter()
        .find(|c| c.id == model.trim())
        .map_or("", |c| t(c.note, c.note_sv))
}

/// What to use instead of a model that is gone or going away.
///
/// Only for models Glide itself used to choose, and only when the company names
/// the replacement or already serves it, so nobody ends up paying more.
pub fn replacement(provider: Provider, model: &str) -> Option<&'static str> {
    Some(match (provider, model.trim()) {
        // Google answers with Flash-Lite since 1 December 2026.
        (Provider::Gemini, "gemini-2.5-flash") => "gemini-3.5-flash-lite",
        (Provider::OpenRouter, "google/gemini-2.5-flash") => "google/gemini-3.5-flash-lite",
        // OpenAI turns it off on 14 January 2027 and names Luna, which costs less.
        (Provider::OpenAi, "gpt-4.1-mini") => "gpt-6-luna",
        (Provider::OpenRouter, "openai/gpt-4.1-mini") => "openai/gpt-6-luna",
        _ => return None,
    })
}

/// Every model from the company that can be Glide's main AI, by name.
///
/// OpenRouter publishes its list, so no key is sent. The others only show a
/// list to someone with a key, and get their own.
pub async fn fetch_all(http: &reqwest::Client, cfg: &AppConfig) -> Result<Vec<String>, String> {
    fetch_all_at(http, cfg, cfg.provider.base_url()).await
}

async fn fetch_all_at(http: &reqwest::Client, cfg: &AppConfig, base: &str) -> Result<Vec<String>, String> {
    let provider = cfg.provider;
    let mut req = http.get(format!("{base}/models"));
    match provider {
        Provider::OpenRouter | Provider::OpenAi => {}
        Provider::Gemini => req = req.query(&[("pageSize", "1000")]),
        Provider::Claude => req = req.query(&[("limit", "1000")]),
    }
    if provider != Provider::OpenRouter {
        let key = cfg
            .api_key(provider)
            .ok_or_else(|| cfg.missing_key_message(provider, t("Settings → Your AI", "Inställningar → Din AI")))?;
        req = crate::providers::with_key(req, provider, &key);
    }
    let label = provider.label();
    let resp = req.send().await.map_err(|e| tf!("Could not reach {label}: {}", "Kunde inte nå {label}: {}", e.without_url()))?;
    match resp.status().as_u16() {
        200..=299 => {}
        401 | 403 => return Err(tf!("{label} rejected the API key.", "{label} godtog inte API-nyckeln.")),
        code => return Err(tf!("{label} didn’t send a list (HTTP {code}). You can still type a model.", "{label} skickade ingen lista (HTTP {code}). Du kan ändå skriva en modell.")),
    }
    let mut data = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        data.extend_from_slice(&chunk.map_err(|e| tf!("Could not read the list: {}", "Listan gick inte att läsa: {}", e.without_url()))?);
        if data.len() > 16 << 20 {
            return Err(tf!("The list from {label} is too large.", "Listan från {label} är för stor."));
        }
    }
    let list = parse_list(provider, &serde_json::from_slice(&data).unwrap_or_default());
    if list.is_empty() {
        return Err(tf!("{label} didn’t list any model that works in Glide. You can still type one.", "{label} hade ingen modell som fungerar i Glide. Du kan ändå skriva en."));
    }
    Ok(list)
}

/// Glide's main AI must read a picture of the screen and call the desktop tool
/// within seconds. Leave out every model that can't.
fn parse_list(provider: Provider, v: &Value) -> Vec<String> {
    let has = |list: &Value, what: &str| {
        list.as_array().is_some_and(|l| l.iter().any(|x| x == what))
    };
    let key = if provider == Provider::Gemini { "models" } else { "data" };
    let mut list: Vec<String> = v[key]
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
            // Batch models are cheaper but answer within a day.
            let batch = id.ends_with(":batch") || id.ends_with("-batch");
            let fits = match provider {
                Provider::OpenRouter => {
                    let kinds = &m["architecture"];
                    let out = &kinds["output_modalities"];
                    // Its own routers list everything their models can make.
                    // Other models that make pictures are for that.
                    let writes = has(out, "text") && (!has(out, "image") || id.starts_with("openrouter/"));
                    writes && !batch && has(&kinds["input_modalities"], "image") && has(&m["supported_parameters"], "tools")
                }
                Provider::Gemini => has(&m["supportedGenerationMethods"], "generateContent") && google_fits(id),
                Provider::OpenAi => openai_fits(id),
                // Every Claude model can call tools.
                Provider::Claude => m["capabilities"]["image_input"]["supported"] == true,
            };
            fits.then(|| id.to_string())
        })
        .collect();
    list.sort();
    list.dedup();
    list
}

/// Parts of names that mean a model is for something else. Google and OpenAI
/// list everything together and give only names.
const OTHER_WORK: [&str; 22] = [
    "image", "nano-banana", "tts", "audio", "speech", "transcribe", "whisper", "realtime", "live",
    "embedding", "moderation", "robotics", "omni", "deep-research", "computer-use", "search", "oss",
    "instruct", "cyber", "chat-latest", "rosalind", "sora",
];

fn google_fits(id: &str) -> bool {
    id.starts_with("gemini-") && !OTHER_WORK.iter().any(|w| id.contains(w))
}

fn openai_fits(id: &str) -> bool {
    // GPT-3.5, the first GPT-4 and the small o models can't see pictures.
    let blind = id.starts_with("gpt-3") || id == "gpt-4" || (id.starts_with("gpt-4-") && !id.contains("turbo"));
    let family = (id.starts_with("gpt-") && !blind)
        || id == "o1"
        || id.starts_with("o1-20")
        || (id.starts_with("o3") && !id.starts_with("o3-mini"))
        || id.starts_with("o4");
    // GPT-4o is spelled with an o for omni, not with the word.
    family && !OTHER_WORK.iter().any(|w| id.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catalogs_only_give_models_that_work_in_glide() {
        let model = |id: &str, input: &[&str], out: &[&str], params: &[&str]| {
            json!({"id": id, "architecture": {"input_modalities": input, "output_modalities": out},
                   "supported_parameters": params})
        };
        let see = ["text", "image"];
        let v = json!({"data": [
            model("z/good", &see, &["text"], &["tools"]),
            model("c/good:free", &see, &["text"], &["tools"]),
            model("z/good", &see, &["text"], &["tools"]),
            model("openrouter/auto", &see, &["text", "image"], &["tools"]),
            model("a/blind", &["text"], &["text"], &["tools"]),
            model("b/no-tools", &see, &["text"], &[]),
            model("c/good:batch", &see, &["text"], &["tools"]),
            model("d/painter", &see, &["text", "image"], &["tools"]),
            model("e/fake\u{202e}name", &see, &["text"], &["tools"]),
        ]});
        assert_eq!(parse_list(Provider::OpenRouter, &v), ["c/good:free", "openrouter/auto", "z/good"]);
        let sees = |yes: bool| json!({"image_input": {"supported": yes}});
        let v = json!({"data": [
            {"id": "claude-opus-5-6", "capabilities": sees(true)},
            {"id": "claude-blind", "capabilities": sees(false)},
            {"id": "claude-unknown", "capabilities": null},
        ]});
        assert_eq!(parse_list(Provider::Claude, &v), ["claude-opus-5-6"]);
    }

    #[test]
    fn plain_lists_leave_out_what_cannot_work() {
        let google = |id: &str, method: &str| json!({"name": format!("models/{id}"), "supportedGenerationMethods": [method]});
        let v = json!({"models": [
            google("gemini-helium", "generateContent"),
            google("gemini-3.8-flash-tts", "generateContent"),
            google("gemini-nano-banana-3", "generateContent"),
            google("gemma-4-31b-it", "generateContent"),
            google("gemini-live-1", "bidiGenerateContent"),
        ]});
        assert_eq!(parse_list(Provider::Gemini, &v), ["gemini-helium"]);

        for id in ["gpt-6-luna", "gpt-6.2-sol-pro", "gpt-4o", "gpt-4o-mini", "gpt-4.1-mini", "gpt-4-turbo", "o3", "o4-mini"] {
            assert!(openai_fits(id), "{id}");
        }
        for id in ["gpt-3.5-turbo", "gpt-4", "gpt-4-0613", "o1-mini", "o3-mini", "gpt-image-2.6-flare", "gpt-4o-audio-preview",
                   "gpt-realtime-2.1", "text-embedding-3-small", "gpt-oss-20b", "omni-moderation-latest", "gpt-5-chat-latest"] {
            assert!(!openai_fits(id), "{id}");
        }
        assert!(parse_list(Provider::OpenAi, &json!("nonsense")).is_empty());
    }

    #[test]
    fn everything_glide_recommends_is_on_the_full_list_too() {
        for p in Provider::ALL {
            for c in choices(p) {
                let v = json!({
                    "models": [{"name": c.id, "supportedGenerationMethods": ["generateContent"]}],
                    "data": [{"id": c.id, "supported_parameters": ["tools"],
                              "architecture": {"input_modalities": ["image"], "output_modalities": ["text"]},
                              "capabilities": {"image_input": {"supported": true}}}]
                });
                assert_eq!(parse_list(p, &v), [c.id]);
            }
        }
    }

    #[tokio::test]
    async fn a_list_that_needs_a_key_is_not_asked_for_without_one() {
        for provider in [Provider::Gemini, Provider::OpenAi, Provider::Claude] {
            let cfg = AppConfig { provider, ..Default::default() };
            if cfg.api_key(provider).is_none() {
                // Nothing listens there, so asking would give another message.
                let err = fetch_all_at(&reqwest::Client::new(), &cfg, "http://127.0.0.1:9").await.unwrap_err();
                assert!(err.contains("API key"), "{err}");
            }
        }
    }

    #[test]
    fn every_provider_starts_with_a_model_on_its_list() {
        for p in Provider::ALL {
            let list = choices(p);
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
        assert_eq!(replacement(Provider::OpenAi, "gpt-4.1"), None);
    }
}
