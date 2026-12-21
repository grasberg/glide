//! Live Interactions WebSocket for `gemini-live-duplex-1`, which hears and talks
//! at the same time and isn't available on the older `BidiGenerateContent` endpoint.
//!
//! Three things differ from the other live models:
//! - The model runs on an unbroken sound stream, so silence is sent whenever the
//!   microphone has nothing, for example while Glide works on the desktop.
//! - It takes no typed text. The app sends that to the main AI instead.
//! - Google bills while the session is open, so Stop ends it on the server too.

use glide_core::lang::t;
use glide_core::tf;
use crate::providers::{
    close_frame_message, gemini_desktop_tool_schema, live_close_message, read_live_steps, scrub_key,
    LiveClientInput, LiveServerEvent,
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error as WsError, Message as WsMessage};

pub const ENDPOINT: &str =
    "wss://generativelanguage.googleapis.com/v1beta/interactions/live";

/// 100 ms of 16 kHz, 16-bit mono sound.
const CHUNK: usize = 3200;
/// Sound that piled up while the app was busy is old news beyond one second.
const MAX_BACKLOG: usize = 10 * CHUNK;

pub fn is_duplex(model: &str) -> bool {
    let model = model.trim();
    model
        .strip_prefix("models/")
        .unwrap_or(model)
        .starts_with("gemini-live-duplex")
}

/// How one connection ended.
enum End {
    Stopped,
    /// Google moves long sessions between servers and asks to connect again.
    Reconnect,
    Closed(String),
}

/// What one server event means for the connection.
enum Next {
    Continue,
    Ready,
    Reconnect,
    Closed(String),
}

struct Session {
    ws_url: String,
    api_key: String,
    create: Value,
    /// Known once Google has created the session.
    id: Option<String>,
    /// Who is speaking in each open transcript, and what has been heard.
    transcripts: HashMap<String, (bool, String)>,
    /// Results that finished while the connection was being replaced.
    results: Vec<Value>,
    /// The newest picture that hasn't been sent.
    picture: Option<String>,
    rx_in: mpsc::UnboundedReceiver<LiveClientInput>,
    tx_out: mpsc::UnboundedSender<LiveServerEvent>,
}

/// Every way this session can end without `Stop` sends `Closed`.
pub fn spawn(
    ws_url: String,
    api_key: String,
    model: &str,
    voice: &str,
    system_prompt: &str,
    rx_in: mpsc::UnboundedReceiver<LiveClientInput>,
    tx_out: mpsc::UnboundedSender<LiveServerEvent>,
) {
    let mut session = Session {
        ws_url,
        api_key,
        create: create_message(model, voice, system_prompt),
        id: None,
        transcripts: HashMap::new(),
        results: Vec::new(),
        picture: None,
        rx_in,
        tx_out,
    };
    tokio::spawn(async move {
        loop {
            match session.run().await {
                End::Stopped => break,
                End::Reconnect => {}
                End::Closed(msg) => {
                    let _ = session.tx_out.send(LiveServerEvent::Closed(msg));
                    break;
                }
            }
        }
    });
}

fn create_message(model: &str, voice: &str, system_prompt: &str) -> Value {
    let model = model.trim();
    let mut speech = json!({});
    if !voice.trim().is_empty() {
        speech["voice"] = voice.trim().into();
    }
    json!({
        "event_type": "interaction.create",
        "model": model.strip_prefix("models/").unwrap_or(model),
        // Required for live sessions: Google keeps no copy to resume later.
        "store": false,
        "system_instruction": system_prompt,
        "tools": [desktop_tool()],
        "generation_config": {
            // The quickest level this model accepts.
            "thinking_level": "low",
            "speech_config": [speech],
            "audio_config": { "input_stream": "audio/pcm;rate=16000" }
        }
    })
}

/// The same desktop tool as the other Gemini connections. This API spells JSON
/// Schema types in lower case.
fn desktop_tool() -> Value {
    fn lower_types(v: &mut Value) {
        match v {
            Value::Object(map) => {
                for (key, value) in map.iter_mut() {
                    match value {
                        Value::String(s) if key == "type" => *s = s.to_lowercase(),
                        _ => lower_types(value),
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(lower_types),
            _ => {}
        }
    }
    let mut tool = gemini_desktop_tool_schema()["functionDeclarations"][0].take();
    lower_types(&mut tool);
    tool["type"] = "function".into();
    tool
}

fn audio_message(pcm: &[u8]) -> Value {
    json!({ "event_type": "input.audio.append", "data": STANDARD.encode(pcm) })
}

async fn send<W>(write: &mut W, msg: &Value) -> Result<(), WsError>
where
    W: Sink<WsMessage, Error = WsError> + Unpin,
{
    write.send(WsMessage::Text(msg.to_string().into())).await
}

impl Session {
    async fn run(&mut self) -> End {
        let mut request = match self.ws_url.as_str().into_client_request() {
            Ok(r) => r,
            Err(e) => return End::Closed(failed(&e)),
        };
        let Ok(mut key) = HeaderValue::from_str(&self.api_key) else {
            return End::Closed(t("The saved Gemini key has characters a key can’t have.", "Den sparade Gemini-nyckeln har tecken som en nyckel inte kan ha.").into());
        };
        key.set_sensitive(true);
        request.headers_mut().insert("x-goog-api-key", key);

        let connected = tokio::select! {
            c = tokio_tungstenite::connect_async(request) => c,
            () = until_stopped(&mut self.rx_in) => return End::Stopped,
        };
        let (mut write, mut read) = match connected {
            Ok((ws, _)) => ws.split(),
            Err(e) => return End::Closed(failed(&e)),
        };
        let first = match &self.id {
            Some(id) => json!({ "event_type": "interaction.connect", "id": id }),
            None => self.create.clone(),
        };
        if send(&mut write, &first).await.is_err() {
            return End::Closed(live_close_message(None, ""));
        }

        let mut ready = false;
        let answer_by = Instant::now() + Duration::from_secs(15);
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut sound: Vec<u8> = Vec::with_capacity(2 * CHUNK);
        let mut quiet_ticks = 0;
        let mut last_picture: Option<Instant> = None;

        loop {
            let sent = tokio::select! {
                input = self.rx_in.recv() => match input {
                    None | Some(LiveClientInput::Stop) => {
                        finish(&mut write, &mut read).await;
                        return End::Stopped;
                    }
                    Some(LiveClientInput::AudioPcm16k(pcm)) => {
                        if ready {
                            sound.extend_from_slice(&pcm);
                            if sound.len() > MAX_BACKLOG {
                                sound.drain(..sound.len() - 2 * CHUNK);
                            }
                        }
                        Ok(())
                    }
                    // The newest one waits for its turn below. A screen that
                    // doesn't change is never sent again.
                    Some(LiveClientInput::VideoJpegB64(b64)) => {
                        self.picture = Some(b64);
                        Ok(())
                    }
                    Some(LiveClientInput::ToolResponse { id, result }) => {
                        let msg = json!({
                            "event_type": "function_result",
                            "call_id": id,
                            "name": "desktop",
                            "is_error": false,
                            "result": { "result": result }
                        });
                        if ready {
                            send(&mut write, &msg).await
                        } else {
                            self.results.push(msg);
                            Ok(())
                        }
                    }
                    // The app doesn't send text here. See the module comment.
                    Some(LiveClientInput::Text(_)) => Ok(()),
                },
                _ = tick.tick() => {
                    if !ready {
                        if Instant::now() > answer_by {
                            return End::Closed(t("Gemini Live didn’t answer. Try again.", "Gemini Live svarade inte. Försök igen.").into());
                        }
                        continue;
                    }
                    // Google drops anything faster than one picture a second.
                    if last_picture.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                        if let Some(b64) = self.picture.take() {
                            last_picture = Some(Instant::now());
                            let msg = json!({
                                "event_type": "input.video.append",
                                "mime_type": "image/jpeg",
                                "data": b64
                            });
                            if send(&mut write, &msg).await.is_err() {
                                return End::Closed(live_close_message(None, ""));
                            }
                        }
                    }
                    let whole = sound.len() - sound.len() % CHUNK;
                    quiet_ticks = if whole > 0 { 0 } else { quiet_ticks + 1 };
                    if whole > 0 {
                        let out: Vec<u8> = sound.drain(..whole).collect();
                        let mut result = Ok(());
                        for chunk in out.chunks(CHUNK) {
                            result = send(&mut write, &audio_message(chunk)).await;
                            if result.is_err() {
                                break;
                            }
                        }
                        result
                    } else if quiet_ticks > 1 {
                        sound.resize(CHUNK, 0);
                        let out = std::mem::take(&mut sound);
                        send(&mut write, &audio_message(&out)).await
                    } else {
                        Ok(())
                    }
                },
                message = read.next() => {
                    let text = match message {
                        None => return End::Closed(live_close_message(None, "")),
                        Some(Err(e)) => {
                            return End::Closed(scrub_key(&tf!("Gemini Live error: {e}", "Fel från Gemini Live: {e}")));
                        }
                        Some(Ok(WsMessage::Close(frame))) => {
                            return End::Closed(close_frame_message(frame));
                        }
                        Some(Ok(WsMessage::Text(t))) => t.to_string(),
                        Some(Ok(WsMessage::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                        Some(Ok(_)) => continue,
                    };
                    match self.handle(&text) {
                        Next::Continue => {}
                        Next::Ready => {
                            ready = true;
                            let _ = self.tx_out.send(LiveServerEvent::Ready);
                            for msg in self.results.drain(..) {
                                let _ = send(&mut write, &msg).await;
                            }
                        }
                        // Without this, a server that only ever says "reconnect"
                        // would be asked forever.
                        Next::Reconnect if ready && self.id.is_some() => {
                            let _ = send(&mut write, &json!({
                                "event_type": "interaction.disconnect"
                            })).await;
                            let _ = write.close().await;
                            let _ = tokio::time::timeout(Duration::from_secs(1), async {
                                while let Some(Ok(_)) = read.next().await {}
                            }).await;
                            return End::Reconnect;
                        }
                        Next::Reconnect => return End::Closed(live_close_message(None, "")),
                        Next::Closed(msg) => {
                            let _ = write.close().await;
                            return End::Closed(msg);
                        }
                    }
                    Ok(())
                }
            };
            if sent.is_err() {
                return End::Closed(live_close_message(None, ""));
            }
        }
    }

    fn handle(&mut self, text: &str) -> Next {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            return Next::Continue;
        };
        let out = |ev| {
            let _ = self.tx_out.send(ev);
        };
        match v["event_type"].as_str().unwrap_or_default() {
            "interaction.created" => {
                let id = v["interaction_id"].as_str().or(v["interaction"]["id"].as_str());
                self.id = id.map(str::to_string);
                return Next::Ready;
            }
            "interaction.connected" => return Next::Ready,
            "interaction.requires_reconnection" => return Next::Reconnect,
            "interaction.completed" | "interaction.cancelled" => {
                return Next::Closed(live_close_message(None, ""));
            }
            "interaction.status_update" if v["status"] == "failed" => {
                return Next::Closed(live_close_message(None, t("the session failed.", "sessionen misslyckades.")));
            }
            "error" => {
                let msg = v["error"]["message"].as_str().unwrap_or_default();
                return Next::Closed(live_close_message(None, msg));
            }
            "output.audio.append" => {
                if let Some(Ok(pcm)) = v["data"].as_str().map(|d| STANDARD.decode(d)) {
                    out(LiveServerEvent::AudioPcm24k(pcm));
                }
            }
            "output.interrupted" => out(LiveServerEvent::Interrupted),
            "output.transcript.start" => {
                let id = v["transcript_id"].as_str().unwrap_or_default();
                self.transcripts
                    .insert(id.to_string(), (v["source"] == "user", String::new()));
            }
            "output.transcript.delta" if v["transcription_type"] != "interim" => {
                let (id, text) = (
                    v["transcript_id"].as_str().unwrap_or_default(),
                    v["text"].as_str().unwrap_or_default(),
                );
                match self.transcripts.get_mut(id) {
                    Some((true, heard)) => {
                        heard.push_str(text);
                        out(LiveServerEvent::InputTranscript(heard.clone()));
                    }
                    Some((false, _)) if !text.is_empty() => {
                        out(LiveServerEvent::TextDelta(text.to_string()));
                    }
                    _ => {}
                }
            }
            "output.transcript.stop" => {
                self.transcripts
                    .remove(v["transcript_id"].as_str().unwrap_or_default());
            }
            "function_call" if v["name"] == "desktop" => {
                let steps = read_live_steps(&v["arguments"]);
                let id = v["call_id"].as_str().unwrap_or("call").to_string();
                out(LiveServerEvent::ToolCall { id, steps });
            }
            _ => {}
        }
        Next::Continue
    }
}

fn failed(e: &WsError) -> String {
    let mut msg = scrub_key(&tf!("Gemini Live connection failed: {e}", "Kunde inte ansluta till Gemini Live: {e}"));
    if let WsError::Http(res) = e {
        if matches!(res.status().as_u16(), 400 | 401 | 403) {
            msg.push_str(t(". Check your key in Settings → Voice.", ". Kontrollera din nyckel i Inställningar → Röst."));
        }
    }
    msg
}

async fn until_stopped(rx: &mut mpsc::UnboundedReceiver<LiveClientInput>) {
    while !matches!(rx.recv().await, None | Some(LiveClientInput::Stop)) {}
}

/// End the session on Google's side, which also ends the billing.
async fn finish<W, R>(write: &mut W, read: &mut R)
where
    W: Sink<WsMessage, Error = WsError> + Unpin,
    R: Stream<Item = Result<WsMessage, WsError>> + Unpin,
{
    if send(write, &json!({ "event_type": "interaction.complete" }))
        .await
        .is_ok()
    {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(Ok(msg)) = read.next().await {
                let done = matches!(&msg, WsMessage::Text(t) if t.contains("interaction.completed"));
                if done || matches!(msg, WsMessage::Close(_)) {
                    break;
                }
            }
        })
        .await;
    }
    let _ = write.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    use tokio_tungstenite::WebSocketStream;

    type Server = WebSocketStream<TcpStream>;

    /// A local stand-in for Google.
    struct Google {
        listener: TcpListener,
    }

    impl Google {
        async fn start() -> (Self, String) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}/live", listener.local_addr().unwrap());
            (Self { listener }, url)
        }

        /// Accept a connection. The key comes in a header, never in the address.
        #[allow(clippy::result_large_err)]
        async fn accept(&self) -> (Server, Value) {
            let (tcp, _) = self.listener.accept().await.unwrap();
            let check = |req: &Request, res: Response| {
                assert_eq!(req.headers()["x-goog-api-key"], "AIzaSecret123");
                assert!(!req.uri().to_string().contains("AIza"));
                Ok(res)
            };
            let mut ws = tokio_tungstenite::accept_hdr_async(tcp, check).await.unwrap();
            let first = receive(&mut ws).await;
            (ws, first)
        }
    }

    async fn receive(ws: &mut Server) -> Value {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("nothing arrived in time")
            .expect("the client left")
            .unwrap();
        serde_json::from_str(msg.to_text().unwrap()).unwrap()
    }

    /// Skip ahead to the next event of this type.
    async fn receive_type(ws: &mut Server, kind: &str) -> Value {
        loop {
            let v = receive(ws).await;
            if v["event_type"] == kind {
                return v;
            }
        }
    }

    async fn say(ws: &mut Server, v: Value) {
        ws.send(WsMessage::Text(v.to_string().into())).await.unwrap();
    }

    fn client(
        url: String,
    ) -> (
        mpsc::UnboundedSender<LiveClientInput>,
        mpsc::UnboundedReceiver<LiveServerEvent>,
    ) {
        let (tx, rx_in) = mpsc::unbounded_channel();
        let (tx_out, rx) = mpsc::unbounded_channel();
        spawn(
            url,
            "AIzaSecret123".into(),
            "models/gemini-live-duplex-1",
            "Aoede",
            "Be brief",
            rx_in,
            tx_out,
        );
        (tx, rx)
    }

    async fn next(rx: &mut mpsc::UnboundedReceiver<LiveServerEvent>) -> LiveServerEvent {
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("no event in time")
            .expect("the session ended without saying so")
    }

    #[test]
    fn only_the_duplex_model_uses_this_connection() {
        assert!(is_duplex("gemini-live-duplex-1"));
        assert!(is_duplex(" models/gemini-live-duplex-1 "));
        assert!(!is_duplex("gemini-live-1"));
        assert!(!is_duplex("gemini-4-live"));
    }

    #[tokio::test]
    async fn it_creates_a_session_and_ends_it_on_stop() {
        let (google, url) = Google::start().await;
        let (tx, mut rx) = client(url);
        let (mut ws, create) = google.accept().await;
        assert_eq!(create["event_type"], "interaction.create");
        assert_eq!(create["model"], "gemini-live-duplex-1");
        assert_eq!(create["store"], false);
        assert_eq!(create["system_instruction"], "Be brief");
        let config = &create["generation_config"];
        assert_eq!(config["speech_config"][0]["voice"], "Aoede");
        assert_eq!(config["thinking_level"], "low", "minimal is refused");
        let tool = &create["tools"][0];
        assert_eq!((&tool["type"], &tool["name"]), (&json!("function"), &json!("desktop")));
        assert_eq!(tool["parameters"]["properties"]["steps"]["type"], "array");
        assert!(!create.to_string().contains("STRING"));

        // Sound from before the session is ready is dropped.
        tx.send(LiveClientInput::AudioPcm16k(vec![9; CHUNK])).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        say(&mut ws, json!({"event_type": "interaction.created", "interaction_id": "i1"})).await;
        assert!(matches!(next(&mut rx).await, LiveServerEvent::Ready));
        for _ in 0..5 {
            tx.send(LiveClientInput::AudioPcm16k(vec![1; 640])).unwrap();
        }
        let heard = receive_type(&mut ws, "input.audio.append").await;
        assert_eq!(heard["data"], STANDARD.encode(vec![1; CHUNK]));

        tx.send(LiveClientInput::Stop).unwrap();
        receive_type(&mut ws, "interaction.complete").await;
        say(&mut ws, json!({"event_type": "interaction.completed"})).await;
        // The person asked for this, so it isn't reported as a failure.
        let left = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
        assert!(matches!(left, Ok(None)));
    }

    #[tokio::test]
    async fn sound_never_stops_and_pictures_keep_to_one_a_second() {
        let (google, url) = Google::start().await;
        let (tx, mut rx) = client(url);
        let (mut ws, _) = google.accept().await;
        tx.send(LiveClientInput::VideoJpegB64("early".into())).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        say(&mut ws, json!({"event_type": "interaction.created", "interaction_id": "i1"})).await;
        assert!(matches!(next(&mut rx).await, LiveServerEvent::Ready));
        assert_eq!(receive_type(&mut ws, "input.video.append").await["data"], "early");
        for i in 0..4 {
            tx.send(LiveClientInput::VideoJpegB64(format!("picture{i}"))).unwrap();
        }
        tx.send(LiveClientInput::Text("typed".into())).unwrap();
        let (mut silent, mut pictures) = (0, Vec::new());
        // Well over a second of silence.
        while silent < 15 {
            let v = receive(&mut ws).await;
            match v["event_type"].as_str().unwrap() {
                "input.audio.append" => {
                    assert_eq!(v["data"], STANDARD.encode(vec![0; CHUNK]));
                    silent += 1;
                }
                "input.video.append" => pictures.push(v["data"].clone()),
                other => panic!("unexpected {other}"),
            }
        }
        // What the screen looks like now always gets there.
        assert_eq!(pictures, ["picture3"]);
        // A long desktop action must not be followed by old sound.
        for _ in 0..200 {
            tx.send(LiveClientInput::AudioPcm16k(vec![1; 640])).unwrap();
        }
        let mut late = 0;
        while receive_type(&mut ws, "input.audio.append").await["data"]
            == STANDARD.encode(vec![1; CHUNK])
            || late == 0
        {
            late += 1;
        }
        assert!(late <= MAX_BACKLOG / CHUNK + 1, "{late} old chunks");
    }

    #[tokio::test]
    async fn it_passes_on_speech_transcripts_and_actions() {
        let (google, url) = Google::start().await;
        let (tx, mut rx) = client(url);
        let (mut ws, _) = google.accept().await;
        for v in [
            json!({"event_type": "interaction.created", "interaction_id": "i1"}),
            json!({"event_type": "step.start"}),
            json!({"event_type": "output.audio.append", "data": STANDARD.encode([1, 2])}),
            json!({"event_type": "output.transcript.start", "transcript_id": "a", "source": "user"}),
            json!({"event_type": "output.transcript.start", "transcript_id": "b", "source": "model"}),
            json!({"event_type": "output.transcript.delta", "transcript_id": "a", "transcription_type": "interim", "text": "Op"}),
            json!({"event_type": "output.transcript.delta", "transcript_id": "a", "transcription_type": "final", "text": "Open "}),
            json!({"event_type": "output.transcript.delta", "transcript_id": "b", "text": "Sure"}),
            json!({"event_type": "output.transcript.delta", "transcript_id": "a", "text": "it"}),
            json!({"event_type": "function_call", "call_id": "c1", "name": "desktop",
                   "arguments": {"steps": [{"action": "press", "text": "enter", "effect": "none"}]}}),
        ] {
            say(&mut ws, v).await;
        }
        assert!(matches!(next(&mut rx).await, LiveServerEvent::Ready));
        assert!(matches!(next(&mut rx).await, LiveServerEvent::AudioPcm24k(p) if p == [1, 2]));
        assert!(matches!(next(&mut rx).await, LiveServerEvent::InputTranscript(t) if t == "Open "));
        assert!(matches!(next(&mut rx).await, LiveServerEvent::TextDelta(t) if t == "Sure"));
        assert!(matches!(next(&mut rx).await, LiveServerEvent::InputTranscript(t) if t == "Open it"));
        let LiveServerEvent::ToolCall { id, steps } = next(&mut rx).await else {
            panic!("expected ToolCall");
        };
        let steps = steps.unwrap();
        assert_eq!((id.as_str(), steps.len(), steps[0].action.as_str()), ("c1", 1, "press"));
        tx.send(LiveClientInput::ToolResponse { id, result: "Done".into() }).unwrap();
        let result = receive_type(&mut ws, "function_result").await;
        assert_eq!(result["call_id"], "c1");
        assert_eq!(result["name"], "desktop");
        assert_eq!(result["result"]["result"], "Done");
    }

    #[tokio::test]
    async fn a_call_with_an_unreadable_step_never_acts() {
        let (google, url) = Google::start().await;
        let (_tx, mut rx) = client(url);
        let (mut ws, _) = google.accept().await;
        say(&mut ws, json!({"event_type": "interaction.created", "interaction_id": "i1"})).await;
        assert!(matches!(next(&mut rx).await, LiveServerEvent::Ready));
        let good = json!({"action": "press", "text": "enter", "effect": "none"});
        for args in [
            json!({"steps": [good, {"text": "no action"}]}),
            json!({"steps": [good, {"action": "click", "x": "500", "y": 5}]}),
            json!({"steps": []}),
            json!([]),
        ] {
            say(&mut ws, json!({"event_type": "function_call", "call_id": "c1", "name": "desktop",
                "arguments": args})).await;
            let LiveServerEvent::ToolCall { id, steps } = next(&mut rx).await else {
                panic!("expected ToolCall");
            };
            assert_eq!(id, "c1");
            assert!(steps.as_ref().is_err_and(|why| why.contains("none of them ran")), "{args}: {steps:?}");
        }
    }

    #[tokio::test]
    async fn it_follows_google_to_another_server() {
        let (google, url) = Google::start().await;
        let (_tx, mut rx) = client(url);
        let (mut ws, _) = google.accept().await;
        say(&mut ws, json!({"event_type": "interaction.created", "interaction_id": "i1"})).await;
        assert!(matches!(next(&mut rx).await, LiveServerEvent::Ready));
        say(&mut ws, json!({"event_type": "interaction.requires_reconnection"})).await;
        receive_type(&mut ws, "interaction.disconnect").await;
        drop(ws);
        let (mut ws, connect) = google.accept().await;
        assert_eq!(connect, json!({"event_type": "interaction.connect", "id": "i1"}));
        say(&mut ws, json!({"event_type": "interaction.connected"})).await;
        assert!(matches!(next(&mut rx).await, LiveServerEvent::Ready));
        receive_type(&mut ws, "input.audio.append").await;
    }

    #[tokio::test]
    async fn an_error_is_shown_without_the_key() {
        let (google, url) = Google::start().await;
        let (_tx, mut rx) = client(url);
        let (mut ws, _) = google.accept().await;
        say(&mut ws, json!({"event_type": "error", "error": {
            "code": "PERMISSION_DENIED", "message": "API key not valid. key=AIzaSecret123"
        }})).await;
        let LiveServerEvent::Closed(msg) = next(&mut rx).await else {
            panic!("expected Closed");
        };
        assert!(msg.contains("API key not valid"), "{msg}");
        assert!(msg.contains("Settings → Voice"), "{msg}");
        assert!(!msg.contains("AIzaSecret123"), "{msg}");
    }
}
