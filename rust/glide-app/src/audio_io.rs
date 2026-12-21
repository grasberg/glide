//! Pure-Rust WASAPI microphone capture, voice activity detection (`SpeechVad`),
//! linear resampler, and streaming PCM16 audio output with 5 ms anti-pop fade.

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
    early_emitted: bool,
    last_early_block: usize,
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
            early_emitted: false,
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
    /// Returns `(rms_level_0_1, Option<completed_wav>, Option<early_partial_wav>)`.
    pub fn push_block_streaming(
        &mut self,
        block: &[u8],
        emit_early: bool,
    ) -> (f32, Option<Vec<u8>>, Option<Vec<u8>>) {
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
                    self.early_emitted = false;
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
        // while the user is still speaking (after ~320 ms pause or every ~2.2 s continuous speech).
        let early = if emit_early && self.chunks.len() >= 42 {
            let short_pause = self.quiet_streak == 16 && !self.early_emitted;
            let periodic_long =
                self.chunks.len().saturating_sub(self.last_early_block) >= 110;
            if short_pause || periodic_long {
                self.early_emitted = true;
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

    /// Force flush any in-progress utterance (e.g. when user toggles mic off).
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        if self.speaking && self.chunks.len() >= 8 {
            self.finish_wav()
        } else {
            self.reset();
            None
        }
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
        self.early_emitted = false;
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
    UtteranceWav(Vec<u8>),
    /// Mid-sentence partial clip for speculative transcription & early action.
    PartialWav(Vec<u8>),
    LivePcm16(Vec<u8>),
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
    _stream: Stream,
    active: Arc<AtomicBool>,
    vad: Arc<Mutex<SpeechVad>>,
    tx: tokio::sync::mpsc::UnboundedSender<MicEvent>,
}

impl MicCapture {
    pub fn start(
        target_rate: u32,
        live_mode: bool,
        emit_early: bool,
        preferred_device: Option<&str>,
        level_bits: Arc<AtomicU32>,
        tx: tokio::sync::mpsc::UnboundedSender<MicEvent>,
    ) -> Result<Self, String> {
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
            .ok_or_else(|| "No microphone found. Check Windows audio settings.".to_string())?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("Microphone config error: {e}"))?;

        let sample_format = supported.sample_format();
        let in_channels = supported.channels() as usize;
        let in_rate = supported.sample_rate().0;
        let config: StreamConfig = supported.into();

        let active = Arc::new(AtomicBool::new(true));
        let active_cb = active.clone();
        let vad = Arc::new(Mutex::new(SpeechVad::new(target_rate)));
        let vad_cb = vad.clone();
        let tx_cb = tx.clone();

        let resampler = Arc::new(Mutex::new(MonoResampler::new(in_rate, target_rate)));
        let pcm_acc = Arc::new(Mutex::new(Vec::<u8>::with_capacity(4096)));
        let block_bytes = (target_rate as usize / 50) * 2;

        let process_mono = move |mono: &[f32]| {
            if !active_cb.load(Ordering::Relaxed) {
                return;
            }
            let mut pcm_guard = pcm_acc.lock().unwrap();
            if let Ok(mut rs) = resampler.lock() {
                rs.push_mono(mono, &mut pcm_guard);
            }
            while pcm_guard.len() >= block_bytes {
                let block: Vec<u8> = pcm_guard.drain(..block_bytes).collect();
                if live_mode {
                    let (_, lvl) = glide_core::audio::measure_audio(&block);
                    level_bits.store((lvl as f32).to_bits(), Ordering::Relaxed);
                    let _ = tx_cb.send(MicEvent::LivePcm16(block));
                } else if let Ok(mut v) = vad_cb.lock() {
                    let (lvl, done_wav, early_wav) = v.push_block_streaming(&block, emit_early);
                    level_bits.store(lvl.to_bits(), Ordering::Relaxed);
                    if let Some(wav) = done_wav {
                        let _ = tx_cb.send(MicEvent::UtteranceWav(wav));
                    } else if let Some(wav) = early_wav {
                        let _ = tx_cb.send(MicEvent::PartialWav(wav));
                    }
                }
            }
        };

        let err_fn = |err| {
            eprintln!("Glide mic stream error: {err}");
        };

        let stream = match sample_format {
            SampleFormat::F32 => {
                let cb = process_mono;
                device
                    .build_input_stream(
                        &config,
                        move |data: &[f32], _| {
                            let mono = downmix_f32(data, in_channels);
                            cb(&mono);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| format!("Could not open microphone: {e}"))?
            }
            SampleFormat::I16 => {
                let cb = process_mono;
                device
                    .build_input_stream(
                        &config,
                        move |data: &[i16], _| {
                            let mono = downmix_i16(data, in_channels);
                            cb(&mono);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| format!("Could not open microphone: {e}"))?
            }
            SampleFormat::U16 => {
                let cb = process_mono;
                device
                    .build_input_stream(
                        &config,
                        move |data: &[u16], _| {
                            let mono = downmix_u16(data, in_channels);
                            cb(&mono);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| format!("Could not open microphone: {e}"))?
            }
            _ => return Err("Unsupported microphone sample format.".to_string()),
        };

        stream
            .play()
            .map_err(|e| format!("Could not start microphone: {e}"))?;

        Ok(Self {
            _stream: stream,
            active,
            vad,
            tx,
        })
    }

    pub fn stop_and_flush(self) {
        self.active.store(false, Ordering::Relaxed);
        if let Ok(mut v) = self.vad.lock() {
            if let Some(wav) = v.flush() {
                let _ = self.tx.send(MicEvent::UtteranceWav(wav));
            }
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

/// Streaming PCM16 audio output (24 kHz mono) with 5 ms fade-out on interrupt/barge-in.
pub struct AudioPlayer {
    _stream: Stream,
    queue: Arc<Mutex<VecDeque<f32>>>,
    fade_samples: Arc<AtomicU32>,
    out_rate: u32,
    level_bits: Arc<AtomicU32>,
}

impl AudioPlayer {
    pub fn start(level_bits: Arc<AtomicU32>) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "No audio output device available.".to_string())?;
        let supported = device
            .default_output_config()
            .map_err(|e| format!("Audio output config error: {e}"))?;
        let out_rate = supported.sample_rate().0;
        let out_ch = supported.channels() as usize;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();

        let queue = Arc::new(Mutex::new(VecDeque::<f32>::with_capacity(out_rate as usize * 4)));
        let q_cb = queue.clone();
        let fade_samples = Arc::new(AtomicU32::new(0));
        let fade_cb = fade_samples.clone();
        let lvl_cb = level_bits.clone();
        let fade_total = ((out_rate as f32) * 0.005).max(1.0); // 5 ms anti-pop ramp

        let next_sample = move |q: &mut VecDeque<f32>| -> f32 {
            let fade = fade_cb.load(Ordering::Relaxed);
            if fade > 0 {
                let s = q.pop_front().unwrap_or(0.0);
                let gain = (fade as f32) / fade_total;
                if fade == 1 {
                    q.clear();
                }
                fade_cb.store(fade - 1, Ordering::Relaxed);
                return s * gain;
            }
            q.pop_front().unwrap_or(0.0)
        };

        let err_fn = |err| eprintln!("Glide speaker stream error: {err}");

        let stream = match sample_format {
            SampleFormat::F32 => device
                .build_output_stream(
                    &config,
                    move |data: &mut [f32], _| {
                        let mut q = q_cb.lock().unwrap();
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
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Audio output error: {e}"))?,
            SampleFormat::I16 => device
                .build_output_stream(
                    &config,
                    move |data: &mut [i16], _| {
                        let mut q = q_cb.lock().unwrap();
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
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Audio output error: {e}"))?,
            _ => return Err("Unsupported audio output format.".to_string()),
        };

        stream.play().map_err(|e| format!("Could not start speaker: {e}"))?;

        Ok(Self {
            _stream: stream,
            queue,
            fade_samples,
            out_rate,
            level_bits,
        })
    }

    /// Push little-endian PCM16 mono audio (e.g. 24 kHz from Gemini Live).
    pub fn push_pcm16(&self, pcm16: &[u8], in_rate: u32) {
        if pcm16.len() < 2 {
            return;
        }
        let samples: Vec<f32> = pcm16
            .as_chunks::<2>().0.iter()
            .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.0)
            .collect();
        let mut q = self.queue.lock().unwrap();
        if in_rate == self.out_rate {
            q.extend(samples);
        } else {
            let ratio = (in_rate as f64) / (self.out_rate as f64);
            let out_len = ((samples.len() as f64) / ratio).round() as usize;
            for i in 0..out_len {
                let pos = i as f64 * ratio;
                let idx = (pos.floor() as usize).min(samples.len() - 1);
                let next = (idx + 1).min(samples.len() - 1);
                let frac = (pos - idx as f64) as f32;
                q.push_back(samples[idx] + (samples[next] - samples[idx]) * frac);
            }
        }
    }

    /// Barge-in / stop: smooth 5 ms fade-out and drain queue.
    pub fn interrupt(&self) {
        let fade = ((self.out_rate as f32) * 0.005).ceil() as u32;
        self.fade_samples.store(fade.max(1), Ordering::Relaxed);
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
    }
}
