//! Pure-Rust WASAPI microphone capture, voice activity detection (`SpeechVad`),
//! linear resampler, and streaming PCM16 audio output with 5 ms anti-pop fade.

use crate::person::Person;
use glide_core::lang::t;
use glide_core::tf;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Exact port of `app/speech.js` energy-based VAD (20 ms blocks at 16 kHz = 640 bytes).
pub struct SpeechVad {
    rate: u32,
    #[cfg(test)]
    block_bytes: usize,
    pre_roll: VecDeque<Vec<u8>>,
    chunks: Vec<Vec<u8>>,
    speaking: bool,
    loud_streak: usize,
    quiet_streak: usize,
    max_blocks: usize,
    last_early_block: usize,
}

/// What a 20 ms block led to: the loudness, a finished sentence, and the words
/// so far.
type Heard = (f32, Option<Vec<u8>>, Option<Vec<u8>>);

impl SpeechVad {
    /// How often the words so far are read during a sentence: 1.5 seconds.
    const LOOK_EVERY: usize = 75;
}

impl SpeechVad {
    pub fn new(rate: u32) -> Self {
        #[cfg(test)]
        let block_samples = (rate as usize) / 50; // 20 ms
        Self {
            rate,
            #[cfg(test)]
            block_bytes: block_samples * 2,
            pre_roll: VecDeque::with_capacity(16),
            chunks: Vec::new(),
            speaking: false,
            loud_streak: 0,
            quiet_streak: 0,
            max_blocks: 50 * 25, // max 25 seconds per utterance
            last_early_block: 0,
        }
    }

    #[cfg(test)]
    pub fn block_bytes(&self) -> usize {
        self.block_bytes
    }

    /// Feed a 20 ms PCM16 little-endian block.
    /// Returns `(rms_level_0_1, Option<completed_wav_bytes>)`.
    #[cfg(test)]
    pub fn push_block(&mut self, block: &[u8]) -> (f32, Option<Vec<u8>>) {
        let (lvl, done, _) = self.push_block_streaming(block, false);
        (lvl, done)
    }

    /// Feed a 20 ms PCM16 LE block with optional mid-sentence early partial WAV emission.
    pub fn push_block_streaming(
        &mut self,
        block: &[u8],
        emit_early: bool,
    ) -> Heard {
        let (_, level) = glide_core::audio::measure_audio(block);
        let loud = glide_core::audio::is_loud(block);

        if !self.speaking {
            if self.pre_roll.len() >= 10 {
                self.pre_roll.pop_front();
            }
            self.pre_roll.push_back(block.to_vec());

            if loud {
                self.loud_streak += 1;
                if self.loud_streak >= 3 {
                    // Speech onset confirmed (60 ms continuous speech)
                    self.speaking = true;
                    self.quiet_streak = 0;
                    self.last_early_block = 0;
                    self.chunks.clear();
                    while let Some(b) = self.pre_roll.pop_front() {
                        self.chunks.push(b);
                    }
                }
            } else {
                self.loud_streak = 0;
            }
            return (level as f32, None, None);
        }

        self.chunks.push(block.to_vec());
        if loud {
            self.quiet_streak = 0;
        } else {
            self.quiet_streak += 1;
        }

        // End utterance after ~850 ms silence (42 blocks) or max length
        if self.quiet_streak >= 42 || self.chunks.len() >= self.max_blocks {
            let wav = self.finish_wav();
            return (level as f32, wav, None);
        }

        // Emit early partial snapshot so Whisper can transcribe & act on safe local commands
        // while the user is still speaking, after a ~320 ms pause and now and then in between.
        let early = if emit_early && self.chunks.len() >= 42 {
            let paused = self.quiet_streak == 16;
            // A pause that has begun is waited for, so the end isn't read twice.
            let due = loud && self.chunks.len() - self.last_early_block >= Self::LOOK_EVERY;
            if paused || due {
                self.last_early_block = self.chunks.len();
                let slices: Vec<&[u8]> = self.chunks.iter().map(|c| c.as_slice()).collect();
                Some(glide_core::audio::encode_wave_bytes(&slices, self.rate))
            } else {
                None
            }
        } else {
            None
        };

        (level as f32, None, early)
    }

    fn finish_wav(&mut self) -> Option<Vec<u8>> {
        let slices: Vec<&[u8]> = self.chunks.iter().map(|c| c.as_slice()).collect();
        let wav = if slices.len() >= 8 {
            Some(glide_core::audio::encode_wave_bytes(&slices, self.rate))
        } else {
            None
        };
        self.reset();
        wav
    }

    pub fn reset(&mut self) {
        self.speaking = false;
        self.loud_streak = 0;
        self.quiet_streak = 0;
        self.last_early_block = 0;
        self.chunks.clear();
        self.pre_roll.clear();
    }
}

/// Linear mono resampler from `in_rate` to `out_rate` -> PCM16 LE bytes.
pub struct MonoResampler {
    in_rate: f64,
    out_rate: f64,
    phase: f64,
    prev: f32,
}

impl MonoResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        Self {
            in_rate: in_rate.max(1) as f64,
            out_rate: out_rate.max(1) as f64,
            phase: 0.0,
            prev: 0.0,
        }
    }

    pub fn push_mono(&mut self, samples: &[f32], out_pcm16: &mut Vec<u8>) {
        if samples.is_empty() {
            return;
        }
        let step = self.in_rate / self.out_rate;
        let len = samples.len() as f64;
        while self.phase < len {
            let idx = self.phase.floor() as isize;
            let frac = (self.phase - (idx as f64)) as f32;
            let s0 = if idx < 0 {
                self.prev
            } else {
                samples[idx as usize]
            };
            let s1 = if idx + 1 < samples.len() as isize {
                samples[(idx + 1).max(0) as usize]
            } else {
                s0
            };
            let val = (s0 + (s1 - s0) * frac).clamp(-1.0, 1.0);
            let i16_val = (val * 32767.0) as i16;
            out_pcm16.extend_from_slice(&i16_val.to_le_bytes());
            self.phase += step;
        }
        self.phase -= len;
        self.prev = *samples.last().unwrap_or(&0.0);
    }
}

pub enum MicEvent {
    /// A whole sentence, for the microphone test.
    UtteranceWav(Vec<u8>),
    /// The words so far, to start with the first part.
    PartialWav(Vec<u8>),
    /// The same when they have just paused, so it may be all that they say.
    PausedWav(Vec<u8>),
    LivePcm16(Vec<u8>),
    /// Someone stopped talking to a live AI, which has heard it all already.
    LiveSentenceEnd,
}

/// What Glide itself listens for while a live AI hears everything. Never a
/// whole sentence: the live AI answers it, and nobody else may.
fn beside_live(vad: &mut SpeechVad, block: &[u8]) -> Option<MicEvent> {
    match vad.push_block_streaming(block, true) {
        (_, Some(_), _) => Some(MicEvent::LiveSentenceEnd),
        (_, _, Some(wav)) if vad.quiet_streak > 0 => Some(MicEvent::PausedWav(wav)),
        (_, _, Some(wav)) => Some(MicEvent::PartialWav(wav)),
        _ => None,
    }
}

/// Tells when someone begins and stops talking. A sentence only counts as over after
/// almost a second, and Glide has to hold still long before that.
#[derive(Default)]
struct Talking {
    /// The last blocks, one bit each: loud or not.
    lately: u32,
    quiet: usize,
    on: bool,
}

impl Talking {
    /// Loud for 160 of 240 ms. A cup on the table is over sooner.
    const VOICE: u32 = 8;
    const LOOK_BACK: u32 = 0xfff;
    /// 400 ms. Google waits for twice that before it answers.
    const PAUSE: usize = 20;

    /// Take one 20 ms block. Returns what has changed.
    fn hear(&mut self, loud: bool) -> Option<bool> {
        self.lately = self.lately << 1 | u32::from(loud);
        self.quiet = if loud { 0 } else { self.quiet + 1 };
        let now = match self.on {
            true => self.quiet < Self::PAUSE,
            false => (self.lately & Self::LOOK_BACK).count_ones() >= Self::VOICE,
        };
        (std::mem::replace(&mut self.on, now) != now).then_some(now)
    }
}

/// Loudest speaker output since it was last read, as `f32` bits.
pub type PlaybackPeak = Arc<AtomicU32>;

/// Keeps Glide's own voice, picked up by the microphone, from reaching a live
/// AI. Google hears that echo as someone talking and cuts the reply short.
///
/// While the speakers play, and shortly after, silence is sent instead of the
/// microphone. The gate learns how loud the echo is here and opens when the
/// microphone is clearly louder than that, so people can still talk over Glide.
/// Works on 20 ms blocks.
struct EchoGate {
    playback: VecDeque<f32>,
    held: VecDeque<Vec<u8>>,
    /// Microphone level per unit of playback level, following the peaks.
    coupling: f32,
    /// How many blocks of playback the echo has been measured in, and the loudest.
    measured: usize,
    loudest: f32,
    loud: usize,
    quiet: usize,
    open: bool,
}

impl EchoGate {
    /// Covers speaker latency and the room's own tail: 400 ms.
    const TAIL_BLOCKS: usize = 20;
    /// Sent when someone talks over Glide, so the first word survives: 300 ms.
    const HELD_BLOCKS: usize = 15;
    /// How long a voice must stand out before it counts: 100 ms.
    const VOICE_BLOCKS: usize = 5;
    /// How long after the voice the gate closes again: 500 ms.
    const CLOSE_BLOCKS: usize = 25;
    const SILENT_PLAYBACK: f32 = 0.002;
    const QUIETEST_VOICE: f32 = 380.0 / 32768.0;
    const VOICE_OVER_ECHO: f32 = 2.0;
    /// The echo is there within 0.3 seconds, so after 0.8 it's known how loud it is.
    const TO_MEASURE: usize = 40;
    /// Quieter playback than this says too little about the echo.
    const TELLS: f32 = 0.02;

    fn new() -> Self {
        Self {
            playback: VecDeque::with_capacity(Self::TAIL_BLOCKS),
            held: VecDeque::with_capacity(Self::HELD_BLOCKS),
            // Start by expecting a loud echo.
            coupling: 3.0,
            measured: 0,
            loudest: 0.0,
            loud: 0,
            quiet: 0,
            open: false,
        }
    }

    /// Take one microphone block and the playback level since the last one.
    /// Returns what to send.
    fn process(&mut self, block: Vec<u8>, playback: f32) -> Vec<Vec<u8>> {
        if self.playback.len() == Self::TAIL_BLOCKS {
            self.playback.pop_front();
        }
        self.playback.push_back(playback);
        let playing = self.playback.iter().copied().fold(0.0, f32::max);
        if playing < Self::SILENT_PLAYBACK {
            // Someone may have started just as Glide finished.
            let mut out: Vec<_> = if self.loud > 0 {
                self.held.drain(..).collect()
            } else {
                Vec::new()
            };
            self.held.clear();
            self.loud = 0;
            self.open = false;
            out.push(block);
            return out;
        }

        let (power, count) = glide_core::audio::pcm16_power(&block);
        let mic = ((power as f64 / count.max(1) as f64).sqrt() / 32768.0) as f32;
        if self.measured < Self::TO_MEASURE && playing > Self::TELLS {
            self.measured += 1;
            self.loudest = self.loudest.max(mic / playing);
            if self.measured == Self::TO_MEASURE {
                // Someone who talked during that time only makes it learn more slowly.
                self.coupling = self.coupling.min((self.loudest * 1.5).max(0.02));
            }
        }
        let voice =
            mic > Self::QUIETEST_VOICE && mic > self.coupling * playing * Self::VOICE_OVER_ECHO;
        if self.open {
            self.quiet = if voice { 0 } else { self.quiet + 1 };
            if self.quiet < Self::CLOSE_BLOCKS {
                return vec![block];
            }
            self.open = false;
            self.loud = 0;
        }
        if voice {
            self.loud += 1;
        } else {
            self.loud = 0;
            self.coupling = (mic / playing).max(self.coupling * 0.99).clamp(0.02, 4.0);
        }
        let silence = vec![0; block.len()];
        if self.held.len() == Self::HELD_BLOCKS {
            self.held.pop_front();
        }
        self.held.push_back(block);
        if self.loud >= Self::VOICE_BLOCKS {
            self.open = true;
            self.quiet = 0;
            return self.held.drain(..).collect();
        }
        vec![silence]
    }
}

/// List available WASAPI microphone input device names for Settings.
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let Ok(devs) = host.input_devices() else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for d in devs {
        if let Ok(n) = d.name() {
            if !n.trim().is_empty() && !names.contains(&n) {
                names.push(n);
            }
        }
    }
    names
}

/// Active microphone capture session using Windows WASAPI via `cpal`.
pub struct MicCapture {
    /// None in a test, which never listens to anyone.
    _stream: Option<Stream>,
    active: Arc<AtomicBool>,
    vad: Arc<Mutex<SpeechVad>>,
    lost: Arc<AtomicBool>,
}

impl MicCapture {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        target_rate: u32,
        live_mode: bool,
        emit_early: bool,
        preferred_device: Option<&str>,
        level_bits: Arc<AtomicU32>,
        // Set when a live AI answers through the speakers.
        playback: Option<PlaybackPeak>,
        // Told at once when someone begins or stops talking to a live AI.
        person: Option<Arc<Person>>,
        tx: tokio::sync::mpsc::UnboundedSender<MicEvent>,
    ) -> Result<Self, String> {
        #[cfg(test)]
        if true {
            if preferred_device == Some("gone") {
                return Err("No microphone".into());
            }
            let vad = Arc::new(Mutex::new(SpeechVad::new(target_rate)));
            return Ok(Self { _stream: None, active: Arc::default(), vad, lost: Arc::default() });
        }
        let host = cpal::default_host();
        let device = preferred_device
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|wanted| {
                host.input_devices().ok().and_then(|mut it| {
                    it.find(|d| d.name().ok().as_deref() == Some(wanted))
                })
            })
            .or_else(|| host.default_input_device())
            .ok_or_else(|| t("No microphone found. Check Windows audio settings.", "Ingen mikrofon hittades. Kontrollera ljudinställningarna i Windows.").to_string())?;
        let supported = device
            .default_input_config()
            .map_err(|e| tf!("Microphone config error: {e}", "Mikrofonens inställningar gick inte att läsa: {e}"))?;

        let sample_format = supported.sample_format();
        let in_channels = supported.channels() as usize;
        let in_rate = supported.sample_rate().0;
        let config: StreamConfig = supported.into();

        let active = Arc::new(AtomicBool::new(true));
        let active_cb = active.clone();
        let active_worker = active.clone();
        let vad = Arc::new(Mutex::new(SpeechVad::new(target_rate)));
        let vad_worker = vad.clone();
        let tx_worker = tx;

        let (raw_tx, raw_rx) = std::sync::mpsc::sync_channel::<Vec<f32>>(128);
        let block_bytes = (target_rate as usize / 50) * 2;
        let _ = std::thread::Builder::new()
            .name("glide-mic-worker".into())
            .spawn(move || {
                let mut resampler = MonoResampler::new(in_rate, target_rate);
                let mut pcm_acc = Vec::<u8>::with_capacity(4096);
                let mut echo = playback.map(|peak| (peak, EchoGate::new()));
                let mut talking = Talking::default();

                while let Ok(mono) = raw_rx.recv() {
                    if !active_worker.load(Ordering::Relaxed) {
                        break;
                    }
                    resampler.push_mono(&mono, &mut pcm_acc);
                    while pcm_acc.len() >= block_bytes {
                        let block: Vec<u8> = pcm_acc.drain(..block_bytes).collect();
                        if live_mode {
                            let (_, lvl) = glide_core::audio::measure_audio(&block);
                            level_bits.store((lvl as f32).to_bits(), Ordering::Relaxed);
                            let blocks = match echo.as_mut() {
                                Some((peak, gate)) => {
                                    let played = f32::from_bits(peak.swap(0, Ordering::Relaxed));
                                    gate.process(block, played)
                                }
                                None => vec![block],
                            };
                            for block in blocks {
                                let changed = talking.hear(glide_core::audio::is_loud(&block));
                                if let (Some(person), Some(on)) = (&person, changed) {
                                    let now = std::time::Instant::now();
                                    if on {
                                        person.voice.begins(now);
                                    } else {
                                        person.voice.ends(now);
                                    }
                                }
                                let mine = if emit_early {
                                    let mut v = vad_worker.lock().unwrap_or_else(|e| e.into_inner());
                                    beside_live(&mut v, &block)
                                } else {
                                    None
                                };
                                let _ = tx_worker.send(MicEvent::LivePcm16(block));
                                if let Some(event) = mine {
                                    let _ = tx_worker.send(event);
                                }
                            }
                        } else {
                            let mut v = vad_worker.lock().unwrap_or_else(|e| e.into_inner());
                            let (lvl, done_wav, _) = v.push_block_streaming(&block, false);
                            drop(v);
                            level_bits.store(lvl.to_bits(), Ordering::Relaxed);
                            if let Some(wav) = done_wav {
                                let _ = tx_worker.send(MicEvent::UtteranceWav(wav));
                            }
                        }
                    }
                }
            })
            .map_err(|e| tf!("Could not start microphone worker: {e}", "Kunde inte starta mikrofonens ljudtråd: {e}"))?;

        // Real-time WASAPI callback: downmix and non-blocking bounded send only (no mutexes, no WAV encoding).
        let process_mono = move |mono: Vec<f32>| {
            if !active_cb.load(Ordering::Relaxed) {
                return;
            }
            let _ = raw_tx.try_send(mono);
        };

        // After an error, nothing more comes from this microphone.
        let lost = Arc::new(AtomicBool::new(false));
        let gone = lost.clone();
        let err_fn = move |_| gone.store(true, Ordering::Relaxed);

        let stream = match sample_format {
            SampleFormat::F32 => {
                let cb = process_mono;
                device
                    .build_input_stream(
                        &config,
                        move |data: &[f32], _| {
                            let mono = downmix_f32(data, in_channels);
                            cb(mono);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| tf!("Could not open microphone: {e}", "Kunde inte öppna mikrofonen: {e}"))?
            }
            SampleFormat::I16 => {
                let cb = process_mono;
                device
                    .build_input_stream(
                        &config,
                        move |data: &[i16], _| {
                            let mono = downmix_i16(data, in_channels);
                            cb(mono);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| tf!("Could not open microphone: {e}", "Kunde inte öppna mikrofonen: {e}"))?
            }
            SampleFormat::U16 => {
                let cb = process_mono;
                device
                    .build_input_stream(
                        &config,
                        move |data: &[u16], _| {
                            let mono = downmix_u16(data, in_channels);
                            cb(mono);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| tf!("Could not open microphone: {e}", "Kunde inte öppna mikrofonen: {e}"))?
            }
            _ => return Err(t("Unsupported microphone sample format.", "Mikrofonens ljudformat stöds inte.").to_string()),
        };

        stream
            .play()
            .map_err(|e| tf!("Could not start microphone: {e}", "Kunde inte starta mikrofonen: {e}"))?;

        Ok(Self {
            _stream: Some(stream),
            active,
            vad,
            lost,
        })
    }

    /// The microphone has disappeared, as when a headset goes back in its case.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// Stop and forget what was being said. For Stop, which must not start anything.
    pub fn stop_and_discard(self) {
        self.active.store(false, Ordering::Relaxed);
        if let Ok(mut v) = self.vad.lock() {
            v.reset();
        }
    }
}

fn downmix_f32(data: &[f32], ch: usize) -> Vec<f32> {
    if ch <= 1 {
        return data.to_vec();
    }
    let inv = 1.0 / (ch as f32);
    data.chunks_exact(ch)
        .map(|f| f.iter().sum::<f32>() * inv)
        .collect()
}

fn downmix_i16(data: &[i16], ch: usize) -> Vec<f32> {
    let ch = ch.max(1);
    let inv = 1.0 / (ch as f32 * 32768.0);
    data.chunks_exact(ch)
        .map(|f| f.iter().map(|&s| s as f32).sum::<f32>() * inv)
        .collect()
}

fn downmix_u16(data: &[u16], ch: usize) -> Vec<f32> {
    let ch = ch.max(1);
    let inv = 1.0 / (ch as f32 * 32768.0);
    data.chunks_exact(ch)
        .map(|f| f.iter().map(|&s| (s as f32) - 32768.0).sum::<f32>() * inv)
        .collect()
}

struct PlayerQueue {
    samples: VecDeque<f32>,
    fade_remaining: u32,
    phase: f64,
    prev: f32,
    last_in_rate: u32,
}

/// Streaming PCM16 audio output (24 kHz mono) with 5 ms fade-out on interrupt/barge-in.
pub struct AudioPlayer {
    _stream: Stream,
    queue: Arc<Mutex<PlayerQueue>>,
    out_rate: u32,
    max_samples: usize,
    level_bits: Arc<AtomicU32>,
    peak: PlaybackPeak,
    lost: Arc<AtomicBool>,
}

impl AudioPlayer {
    pub fn start(level_bits: Arc<AtomicU32>) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| t("No audio output device available.", "Ingen högtalare hittades.").to_string())?;
        let supported = device
            .default_output_config()
            .map_err(|e| tf!("Audio output config error: {e}", "Högtalarens inställningar gick inte att läsa: {e}"))?;
        let out_rate = supported.sample_rate().0;
        let out_ch = supported.channels() as usize;
        if out_rate == 0 || out_ch == 0 {
            return Err(t("Invalid audio output configuration.", "Ogiltig ljudinställning för högtalaren.").to_string());
        }
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let max_samples = (out_rate as usize).saturating_mul(30);

        let queue = Arc::new(Mutex::new(PlayerQueue {
            samples: VecDeque::with_capacity((out_rate as usize).saturating_mul(4)),
            fade_remaining: 0,
            phase: 0.0,
            prev: 0.0,
            last_in_rate: 0,
        }));
        let q_cb = queue.clone();
        let lvl_cb = level_bits.clone();
        let peak = PlaybackPeak::default();
        let peak_cb = peak.clone();
        let fade_total = ((out_rate as f32) * 0.005).max(1.0); // 5 ms anti-pop ramp

        let next_sample = move |q: &mut PlayerQueue| -> f32 {
            if q.fade_remaining > 0 {
                let fade = q.fade_remaining;
                let s = q.samples.pop_front().unwrap_or(0.0);
                let gain = (fade as f32) / fade_total;
                if fade == 1 {
                    q.samples.clear();
                }
                q.fade_remaining = fade - 1;
                return s * gain;
            }
            q.samples.pop_front().unwrap_or(0.0)
        };

        let lost = Arc::new(AtomicBool::new(false));
        let gone = lost.clone();
        let err_fn = move |_| gone.store(true, Ordering::Relaxed);

        let stream = match sample_format {
            SampleFormat::F32 => device
                .build_output_stream(
                    &config,
                    move |data: &mut [f32], _| {
                        let Ok(mut q) = q_cb.try_lock() else {
                            data.fill(0.0);
                            return;
                        };
                        let mut sum_sq = 0.0f32;
                        let mut n = 0usize;
                        for frame in data.chunks_exact_mut(out_ch) {
                            let s = next_sample(&mut q);
                            sum_sq += s * s;
                            n += 1;
                            for ch in frame.iter_mut() {
                                *ch = s;
                            }
                        }
                        if n > 0 {
                            let rms = (sum_sq / n as f32).sqrt().clamp(0.0, 1.0);
                            lvl_cb.store((rms * 2.5).min(1.0).to_bits(), Ordering::Relaxed);
                            peak_cb.fetch_max(rms.to_bits(), Ordering::Relaxed);
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| tf!("Audio output error: {e}", "Fel i ljudet ut: {e}"))?,
            SampleFormat::I16 => device
                .build_output_stream(
                    &config,
                    move |data: &mut [i16], _| {
                        let Ok(mut q) = q_cb.try_lock() else {
                            data.fill(0);
                            return;
                        };
                        let mut sum_sq = 0.0f32;
                        let mut n = 0usize;
                        for frame in data.chunks_exact_mut(out_ch) {
                            let s = next_sample(&mut q);
                            sum_sq += s * s;
                            n += 1;
                            let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                            for ch in frame.iter_mut() {
                                *ch = v;
                            }
                        }
                        if n > 0 {
                            let rms = (sum_sq / n as f32).sqrt().clamp(0.0, 1.0);
                            lvl_cb.store((rms * 2.5).min(1.0).to_bits(), Ordering::Relaxed);
                            peak_cb.fetch_max(rms.to_bits(), Ordering::Relaxed);
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| tf!("Audio output error: {e}", "Fel i ljudet ut: {e}"))?,
            _ => return Err(t("Unsupported audio output format.", "Högtalarens ljudformat stöds inte.").to_string()),
        };

        stream.play().map_err(|e| tf!("Could not start speaker: {e}", "Kunde inte starta högtalaren: {e}"))?;

        Ok(Self {
            _stream: stream,
            queue,
            out_rate,
            max_samples,
            level_bits,
            peak,
            lost,
        })
    }

    /// The speaker has disappeared.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// For the microphone, so it can tell Glide's voice from a person's.
    pub fn playback_peak(&self) -> PlaybackPeak {
        self.peak.clone()
    }

    /// Push little-endian PCM16 mono audio (e.g. 24 kHz from Gemini Live).
    pub fn push_pcm16(&self, pcm16: &[u8], in_rate: u32) {
        if pcm16.len() < 2 || in_rate == 0 || self.out_rate == 0 {
            return;
        }
        let samples: Vec<f32> = pcm16
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.0)
            .collect();
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.fade_remaining > 0 {
            q.samples.clear();
            q.fade_remaining = 0;
            q.phase = 0.0;
            q.prev = 0.0;
        }
        if q.last_in_rate != in_rate {
            q.last_in_rate = in_rate;
            q.phase = 0.0;
            q.prev = 0.0;
        }
        if in_rate == self.out_rate {
            q.samples.extend(samples);
        } else {
            let step = (in_rate as f64) / (self.out_rate as f64);
            let len = samples.len() as f64;
            while q.phase < len {
                let idx = q.phase.floor() as isize;
                let frac = (q.phase - (idx as f64)) as f32;
                let s0 = if idx < 0 { q.prev } else { samples[idx as usize] };
                let s1 = if idx + 1 < samples.len() as isize {
                    samples[(idx + 1).max(0) as usize]
                } else {
                    s0
                };
                q.samples.push_back((s0 + (s1 - s0) * frac).clamp(-1.0, 1.0));
                q.phase += step;
            }
            q.phase -= len;
            q.prev = *samples.last().unwrap_or(&0.0);
        }
        if q.samples.len() > self.max_samples {
            let excess = q.samples.len() - self.max_samples;
            q.samples.drain(..excess);
        }
    }

    /// Barge-in / stop: smooth 5 ms fade-out and drain queue.
    pub fn interrupt(&self) {
        let fade = ((self.out_rate as f32) * 0.005).ceil() as u32;
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if !q.samples.is_empty() {
            q.fade_remaining = fade.max(1);
        }
        q.phase = 0.0;
        q.prev = 0.0;
        self.level_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vad_detects_speech_onset_and_end_pause() {
        let mut vad = SpeechVad::new(16000);
        let silence = vec![0u8; vad.block_bytes()];
        let mut loud = Vec::with_capacity(vad.block_bytes());
        for i in 0..(vad.block_bytes() / 2) {
            let s = ((i as f32 * 0.25).sin() * 10000.0) as i16;
            loud.extend_from_slice(&s.to_le_bytes());
        }

        // Silence before speech
        for _ in 0..5 {
            assert!(vad.push_block(&silence).1.is_none());
        }
        // 15 blocks (300 ms) of speech
        for _ in 0..15 {
            assert!(vad.push_block(&loud).1.is_none());
        }
        // Silence tail triggers completion
        let mut wav = None;
        for _ in 0..50 {
            if let (_, Some(w)) = vad.push_block(&silence) {
                wav = Some(w);
                break;
            }
        }
        let w = wav.expect("VAD should emit completed WAV");
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..12], b"WAVE");
    }

    /// A 20 ms block at this RMS level.
    fn block_at(rms: f32) -> Vec<u8> {
        (0..320)
            .flat_map(|i| {
                let s = (i as f32 * 0.4).sin() * rms * std::f32::consts::SQRT_2;
                ((s * 32768.0).clamp(-32768.0, 32767.0) as i16).to_le_bytes()
            })
            .collect()
    }

    /// Speech-like playback: syllables with short dips and longer pauses.
    fn voice_level(i: usize) -> f32 {
        if i % 120 > 100 {
            0.0
        } else {
            0.02 + 0.13 * ((i as f32) * 0.45).sin().abs()
        }
    }

    /// Glide talks for `blocks` with its echo reaching the microphone after
    /// `delay` blocks at `coupling`, over faint room noise.
    fn hear_echo(gate: &mut EchoGate, blocks: usize, coupling: f32, delay: usize) -> Vec<Vec<u8>> {
        (0..blocks)
            .flat_map(|i| {
                let heard = if i < delay { 0.0 } else { voice_level(i - delay) };
                gate.process(block_at(heard * coupling + 0.002), voice_level(i))
            })
            .collect()
    }

    #[test]
    fn glides_own_voice_never_reaches_a_live_ai() {
        for coupling in [0.05_f32, 0.3, 1.0, 2.5] {
            for delay in [1, 5, 14] {
                let mut gate = EchoGate::new();
                // Without the gate, all but the faintest echo passes for speech.
                assert_eq!(
                    glide_core::audio::is_loud(&block_at(0.15 * coupling)),
                    coupling >= 0.1
                );
                let sent = hear_echo(&mut gate, 3000, coupling, delay);
                assert_eq!(sent.len(), 3000, "the stream keeps its pace");
                let leaked = sent.iter().filter(|b| b.iter().any(|&v| v != 0)).count();
                assert_eq!(leaked, 0, "coupling {coupling}, delay {delay}");
            }
        }
    }

    #[test]
    fn talking_over_glide_gets_through_with_the_first_word() {
        // Headphones, quiet speakers and louder ones.
        for (coupling, voice) in [(0.0, 0.03), (0.1, 0.06), (0.3, 0.15)] {
            let mut gate = EchoGate::new();
            hear_echo(&mut gate, 600, coupling, 5);
            let mut sent = Vec::new();
            let mut opened = None;
            for i in 0..50 {
                let mic = voice + voice_level(i) * coupling;
                let out = gate.process(block_at(mic), voice_level(i));
                if opened.is_none() && out.iter().any(|b| b.iter().any(|&v| v != 0)) {
                    opened = Some(i);
                    // Every block since the person started is in what is sent.
                    assert!(out.len() > i, "the first word is cut: {} of {i}", out.len());
                }
                sent.extend(out);
            }
            assert!(opened.is_some_and(|i| i < 15), "coupling {coupling}: {opened:?}");
            // Afterwards the gate closes and the echo stays out again.
            hear_echo(&mut gate, 60, coupling, 5);
            let later = hear_echo(&mut gate, 200, coupling, 5);
            assert!(later.iter().all(|b| b.iter().all(|&v| v == 0)));
        }
    }

    #[test]
    fn someone_can_talk_over_glide_after_its_first_second() {
        for (coupling, voice) in [(0.0, 0.06), (0.1, 0.06), (0.3, 0.15)] {
            let mut gate = EchoGate::new();
            // It took 3.4 to 5.4 seconds before the gate measured the echo.
            hear_echo(&mut gate, 60, coupling, 5);
            let opened = (60..120).find(|&i| {
                let out = gate.process(block_at(voice + voice_level(i) * coupling), voice_level(i));
                out.iter().any(|b| b.iter().any(|&v| v != 0))
            });
            assert!(opened.is_some_and(|i| i < 90), "coupling {coupling}: {opened:?}");
        }
    }

    #[test]
    fn a_voice_is_noticed_sooner_than_a_sentence_ends() {
        let mut talking = Talking::default();
        // Something put down on the table.
        for i in 0..40 {
            assert_eq!(talking.hear(i < 4), None);
        }
        let began = (1..20).find(|_| talking.hear(true) == Some(true)).unwrap();
        assert!(began <= 8, "{began} blocks");
        // Between two words.
        for i in 0..60 {
            assert_eq!(talking.hear(i % 20 >= 12), None);
        }
        let ended = (1..60).find(|_| talking.hear(false) == Some(false)).unwrap();
        assert!(ended <= 20, "{ended} blocks");
    }

    #[test]
    fn the_microphone_is_untouched_when_glide_is_quiet() {
        let mut gate = EchoGate::new();
        for _ in 0..100 {
            assert_eq!(gate.process(block_at(0.01), 0.0), vec![block_at(0.01)]);
        }
        hear_echo(&mut gate, 200, 0.2, 5);
        // The tail of the echo is still held back, then it opens fully.
        for _ in 0..EchoGate::TAIL_BLOCKS {
            gate.process(block_at(0.001), 0.0);
        }
        assert_eq!(gate.process(block_at(0.05), 0.0), vec![block_at(0.05)]);
    }

    #[test]
    fn a_live_ai_is_the_only_one_that_gets_the_whole_sentence() {
        let mut vad = SpeechVad::new(16000);
        let mut looks = 0;
        let mut ends = 0;
        let mut pauses = 0;
        for i in 0..400 {
            // Two sentences of three seconds, each with a second of silence after it.
            let block = block_at(if i % 200 < 150 { 0.1 } else { 0.0 });
            match beside_live(&mut vad, &block) {
                Some(MicEvent::PartialWav(_)) => {
                    assert!(i % 200 < 150, "they talk ({i})");
                    looks += 1;
                }
                Some(MicEvent::PausedWav(_)) => {
                    assert!(i % 200 > 150, "they have paused ({i})");
                    pauses += 1;
                }
                Some(MicEvent::LiveSentenceEnd) => ends += 1,
                Some(_) => panic!("nothing else may come from here"),
                None => {}
            }
        }
        assert_eq!((ends, pauses), (2, 2));
        assert!(looks >= 2, "{looks}");
    }

    #[test]
    fn resampler_produces_expected_length() {
        let mut rs = MonoResampler::new(48000, 16000);
        let input = vec![0.25f32; 4800]; // 100 ms @ 48 kHz
        let mut out = Vec::new();
        rs.push_mono(&input, &mut out);
        // Should be ~1600 samples = 3200 bytes
        assert!((out.len() as isize - 3200).abs() <= 4);
    }

    #[test]
    fn vad_emits_early_partial_wav_on_short_pause() {
        let mut vad = SpeechVad::new(16000);
        let silence = vec![0u8; vad.block_bytes()];
        let mut loud = Vec::with_capacity(vad.block_bytes());
        for i in 0..(vad.block_bytes() / 2) {
            let s = ((i as f32 * 0.25).sin() * 10000.0) as i16;
            loud.extend_from_slice(&s.to_le_bytes());
        }

        // 50 blocks (1000 ms) of speech
        for _ in 0..50 {
            let (_, done, early) = vad.push_block_streaming(&loud, true);
            assert!(done.is_none());
            assert!(early.is_none());
        }
        // Short 320 ms pause emits an early partial WAV BEFORE the final utterance closes
        let mut early_wav = None;
        for _ in 0..20 {
            let (_, done, early) = vad.push_block_streaming(&silence, true);
            assert!(done.is_none());
            if early.is_some() {
                early_wav = early;
                break;
            }
        }
        let ew = early_wav.expect("VAD should emit early partial WAV on short pause");
        assert_eq!(&ew[0..4], b"RIFF");

        // Someone who goes on without a pause is heard on the way, too.
        vad.reset();
        for _ in 0..2 {
            let blocks = (1..200).find_map(|i| vad.push_block_streaming(&loud, true).2.map(|_| i));
            let blocks = blocks.expect("the words so far");
            assert!(blocks <= SpeechVad::LOOK_EVERY, "{blocks} blocks");
        }
    }
}
