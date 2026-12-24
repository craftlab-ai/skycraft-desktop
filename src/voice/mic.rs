use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
    mpsc::Sender,
};
use std::time::{Duration, Instant};

/// Utterance event sent from the WASAPI audio thread to the Whisper worker thread.
/// Implements Freefall's `EarlyTranscriber`: starts transcribing at 250ms silence,
/// then either confirms in 0ms (`ConfirmEarly`) or sends full audio (`Final`) if speech resumed.
pub enum MicUtterance {
    Early(Vec<f32>),
    ConfirmEarly,
    Final(Vec<f32>),
}

/// Continuously listens to the default Windows microphone via WASAPI (`cpal`).
/// Features:
/// - Anti-echo lock while TTS speaks
/// - 300ms pre-roll ring buffer (never clips the first syllable)
/// - Adaptive ambient noise floor + Noise Escape (constant fan/cooler noise never hangs VAD)
/// - Digital silence pre-filter (< -54 dBFS)
/// - EarlyTranscriber speculative trigger at 250ms silence
pub struct MicListener {
    _stream: cpal::Stream,
}

impl MicListener {
    pub fn start(
        listening_enabled: Arc<AtomicBool>,
        tts_speaking: Arc<AtomicBool>,
        barge_in_headset: Arc<AtomicBool>,
        mic_level_bits: Arc<AtomicU32>,
        utterance_tx: Sender<MicUtterance>,
    ) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| anyhow!("Nenhum microfone padrão encontrado no Windows"))?;

        let config = device
            .default_input_config()
            .map_err(|e| anyhow!("Falha ao ler configuração do microfone: {e}"))?;

        let sample_rate = config.sample_rate().0;
        let channels = config.channels() as usize;

        let mut speech_buf: Vec<f32> = Vec::with_capacity(sample_rate as usize * 15);
        let pre_roll_cap = ((sample_rate as usize) * 300) / 1000;
        let mut pre_roll: VecDeque<f32> = VecDeque::with_capacity(pre_roll_cap + 1024);
        let mut vad = VadState::new();

        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => {
                let err_level = mic_level_bits.clone();
                device.build_input_stream(
                    &config.into(),
                    move |data: &[f32], _| {
                        process_samples(
                            data,
                            channels,
                            sample_rate,
                            &listening_enabled,
                            &tts_speaking,
                            &barge_in_headset,
                            &mic_level_bits,
                            &utterance_tx,
                            &mut speech_buf,
                            &mut pre_roll,
                            pre_roll_cap,
                            &mut vad,
                        );
                    },
                    move |err| {
                        err_level.store(0.0_f32.to_bits(), Ordering::Relaxed);
                        eprintln!("Erro no stream de microfone: {err}");
                    },
                    None,
                )?
            }
            cpal::SampleFormat::I16 => {
                let err_level = mic_level_bits.clone();
                device.build_input_stream(
                    &config.into(),
                    move |data: &[i16], _| {
                        let converted: Vec<f32> =
                            data.iter().map(|&s| s as f32 / i16::MAX as f32).collect();
                        process_samples(
                            &converted,
                            channels,
                            sample_rate,
                            &listening_enabled,
                            &tts_speaking,
                            &barge_in_headset,
                            &mic_level_bits,
                            &utterance_tx,
                            &mut speech_buf,
                            &mut pre_roll,
                            pre_roll_cap,
                            &mut vad,
                        );
                    },
                    move |err| {
                        err_level.store(0.0_f32.to_bits(), Ordering::Relaxed);
                        eprintln!("Erro no stream de microfone: {err}");
                    },
                    None,
                )?
            }
            cpal::SampleFormat::U16 => {
                let err_level = mic_level_bits.clone();
                device.build_input_stream(
                    &config.into(),
                    move |data: &[u16], _| {
                        let converted: Vec<f32> = data
                            .iter()
                            .map(|&s| (s as f32 - 32768.0) / 32768.0)
                            .collect();
                        process_samples(
                            &converted,
                            channels,
                            sample_rate,
                            &listening_enabled,
                            &tts_speaking,
                            &barge_in_headset,
                            &mic_level_bits,
                            &utterance_tx,
                            &mut speech_buf,
                            &mut pre_roll,
                            pre_roll_cap,
                            &mut vad,
                        );
                    },
                    move |err| {
                        err_level.store(0.0_f32.to_bits(), Ordering::Relaxed);
                        eprintln!("Erro no stream de microfone: {err}");
                    },
                    None,
                )?
            }
            other => return Err(anyhow!("Formato de áudio não suportado: {other:?}")),
        };

        stream
            .play()
            .map_err(|e| anyhow!("Falha ao iniciar captura do microfone: {e}"))?;

        Ok(Self { _stream: stream })
    }
}

struct VadState {
    is_speaking: bool,
    noise_floor: f32,
    peak_rms: f32,
    steady_noise_since: Option<Instant>,
    steady_ref_rms: f32,
    flat_noise_since: Option<Instant>,
    flat_ref_rms: f32,
    early_sent: bool,
    last_voice_time: Instant,
    speech_start: Instant,
}

impl VadState {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            is_speaking: false,
            noise_floor: 0.008,
            peak_rms: 0.0,
            steady_noise_since: None,
            steady_ref_rms: 0.0,
            flat_noise_since: None,
            flat_ref_rms: 0.0,
            early_sent: false,
            last_voice_time: now,
            speech_start: now,
        }
    }

    fn reset_utterance(&mut self) {
        self.is_speaking = false;
        self.peak_rms = 0.0;
        self.steady_noise_since = None;
        self.flat_noise_since = None;
        self.early_sent = false;
    }
}

#[allow(clippy::too_many_arguments)]
fn process_samples(
    interleaved: &[f32],
    channels: usize,
    sample_rate: u32,
    listening_enabled: &AtomicBool,
    tts_speaking: &AtomicBool,
    barge_in_headset: &AtomicBool,
    mic_level_bits: &AtomicU32,
    utterance_tx: &Sender<MicUtterance>,
    speech_buf: &mut Vec<f32>,
    pre_roll: &mut VecDeque<f32>,
    pre_roll_cap: usize,
    vad: &mut VadState,
) {
    let tts_active = tts_speaking.load(Ordering::Relaxed);
    let allow_barge_in = barge_in_headset.load(Ordering::Relaxed);
    // Default fail-safe anti-eco: pause mic while TTS speaks unless user enabled Headset Barge-in
    if !listening_enabled.load(Ordering::Relaxed) || (tts_active && !allow_barge_in) {
        mic_level_bits.store(0.0_f32.to_bits(), Ordering::Relaxed);
        pre_roll.clear();
        if vad.is_speaking {
            vad.reset_utterance();
            speech_buf.clear();
        }
        return;
    }

    let ch = channels.max(1);
    let mut mono = Vec::with_capacity(interleaved.len() / ch);
    let mut sum_sq = 0.0_f32;

    for frame in interleaved.chunks(ch) {
        let s = frame.iter().copied().sum::<f32>() / ch as f32;
        mono.push(s);
        sum_sq += s * s;
    }

    let rms = if mono.is_empty() {
        0.0
    } else {
        (sum_sq / mono.len() as f32).sqrt()
    };

    if !vad.is_speaking {
        vad.noise_floor = (vad.noise_floor * 0.96 + rms * 0.04).clamp(0.004, 0.04);
    }
    let base_threshold = (vad.noise_floor * 2.6).max(0.016);
    // During Headset Barge-in while TTS plays, require a stronger vocal signal (+45%) to prevent bleed
    let dynamic_threshold = if tts_active {
        (base_threshold * 1.45).max(0.028)
    } else {
        base_threshold
    };

    let visual_level = ((rms - vad.noise_floor).max(0.0) * 16.0).clamp(0.0, 1.0);
    mic_level_bits.store(visual_level.to_bits(), Ordering::Relaxed);

    let now = Instant::now();
    let early_silence = Duration::from_millis(250);
    let final_silence = Duration::from_millis(540);
    let min_speech_dur = Duration::from_millis(350);
    let max_speech_dur = Duration::from_secs(15);

    // Spectral speech-band probability (300–3400Hz formants vs. hum/hiss + ZCR)
    // Only reject opening a NEW utterance on clearly non-vocal stationary hum/hiss.
    let spectral_ok = vad.is_speaking || speech_band_score(&mono, sample_rate) >= 0.22;

    if rms >= dynamic_threshold && spectral_ok {
        if !vad.is_speaking {
            vad.is_speaking = true;
            vad.speech_start = now;
            vad.peak_rms = rms;
            vad.steady_noise_since = None;
            vad.flat_noise_since = Some(now);
            vad.flat_ref_rms = rms;
            vad.early_sent = false;
            speech_buf.clear();
            speech_buf.extend(pre_roll.drain(..));
        } else {
            if rms > vad.peak_rms {
                vad.peak_rms = rms;
            }
            // Speech resumed after early speculative dispatch -> invalidate early
            if vad.early_sent {
                vad.early_sent = false;
            }
        }

        // Stationary noise escape: even if noise started from rest (so peak_rms == rms),
        // an unmodulated signal staying within 1.45x for >= 2.5s is fan/AC hum, not speech.
        match vad.flat_noise_since {
            None => {
                vad.flat_noise_since = Some(now);
                vad.flat_ref_rms = rms;
            }
            Some(since) => {
                let flat_ratio =
                    (rms / vad.flat_ref_rms.max(1e-5)).max(vad.flat_ref_rms / rms.max(1e-5));
                if flat_ratio <= 1.45 {
                    if now.duration_since(since) >= Duration::from_millis(2500) {
                        vad.noise_floor = (rms * 1.15).clamp(0.004, 0.05);
                        speech_buf.clear();
                        vad.reset_utterance();
                        return;
                    }
                } else {
                    vad.flat_noise_since = Some(now);
                    vad.flat_ref_rms = rms;
                }
            }
        }

        // Noise Escape: detect steady ambient noise (fan/cooler) >= 10dB below peak RMS
        if rms < vad.peak_rms * 0.32 {
            match vad.steady_noise_since {
                None => {
                    vad.steady_noise_since = Some(now);
                    vad.steady_ref_rms = rms;
                }
                Some(since) => {
                    let ratio = (rms / vad.steady_ref_rms.max(1e-5))
                        .max(vad.steady_ref_rms / rms.max(1e-5));
                    if ratio <= 2.0 {
                        if now.duration_since(since) >= Duration::from_millis(700) {
                            // Escape steady fan noise and lift noise floor
                            vad.noise_floor = (rms * 1.15).clamp(0.004, 0.05);
                            finalize_utterance(speech_buf, sample_rate, vad, utterance_tx);
                            return;
                        }
                    } else {
                        vad.steady_noise_since = Some(now);
                        vad.steady_ref_rms = rms;
                    }
                }
            }
        } else {
            vad.steady_noise_since = None;
            vad.last_voice_time = now;
        }

        speech_buf.extend_from_slice(&mono);

        // Hard duration & memory cap even under continuous loud signal >= dynamic_threshold
        let max_samples = (sample_rate as usize).saturating_mul(16).max(16_000);
        if now.duration_since(vad.speech_start) >= max_speech_dur
            || speech_buf.len() >= max_samples
        {
            finalize_utterance(speech_buf, sample_rate, vad, utterance_tx);
        }
    } else if vad.is_speaking {
        speech_buf.extend_from_slice(&mono);
        let silent_for = now.duration_since(vad.last_voice_time);
        let spoken_for = now.duration_since(vad.speech_start);

        // Speculative EarlyTranscriber at 250ms silence!
        if !vad.early_sent
            && silent_for >= early_silence
            && spoken_for >= min_speech_dur
            && has_real_signal(speech_buf)
        {
            let pcm_16k = resample_linear(speech_buf, sample_rate, 16_000);
            let _ = utterance_tx.send(MicUtterance::Early(pcm_16k));
            vad.early_sent = true;
        }

        if silent_for >= final_silence || spoken_for >= max_speech_dur {
            if spoken_for >= min_speech_dur {
                finalize_utterance(speech_buf, sample_rate, vad, utterance_tx);
            } else {
                speech_buf.clear();
                vad.reset_utterance();
            }
        }
    } else {
        for &s in &mono {
            pre_roll.push_back(s);
        }
        while pre_roll.len() > pre_roll_cap {
            pre_roll.pop_front();
        }
    }
}

fn finalize_utterance(
    speech_buf: &mut Vec<f32>,
    sample_rate: u32,
    vad: &mut VadState,
    utterance_tx: &Sender<MicUtterance>,
) {
    if vad.early_sent {
        let _ = utterance_tx.send(MicUtterance::ConfirmEarly);
    } else if !speech_buf.is_empty() && has_real_signal(speech_buf) {
        let pcm_16k = resample_linear(speech_buf, sample_rate, 16_000);
        let _ = utterance_tx.send(MicUtterance::Final(pcm_16k));
    }
    speech_buf.clear();
    vad.reset_utterance();
}

/// Goertzel single-frequency power estimator (O(N), zero allocations, real-time safe on audio thread).
fn goertzel_power(samples: &[f32], sample_rate: f32, target_hz: f32) -> f32 {
    if samples.len() < 16 || target_hz <= 0.0 || target_hz >= sample_rate * 0.48 {
        return 0.0;
    }
    let omega = 2.0 * std::f32::consts::PI * target_hz / sample_rate;
    let coeff = 2.0 * omega.cos();
    let mut s0;
    let mut s1 = 0.0_f32;
    let mut s2 = 0.0_f32;
    for &x in samples {
        s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    (power / (samples.len() as f32)).max(0.0)
}

/// Computes a `[0.0, 1.0]` speech-likelihood score combining Goertzel vocal-formant energy
/// (300–3400 Hz) against low-frequency hum (60/120 Hz) and high-frequency hiss (5500/7000 Hz),
/// plus zero-crossing-rate (ZCR) sanity bounds. Rejects AC hum, fan rumble, and crisp keyboard hiss.
pub fn speech_band_score(samples: &[f32], sample_rate: u32) -> f32 {
    if samples.len() < 32 || sample_rate < 8_000 {
        return 1.0;
    }
    // Check at most 512 samples for constant < 30 µs audio-thread latency
    let slice = if samples.len() > 512 {
        &samples[samples.len() - 512..]
    } else {
        samples
    };
    let sr = sample_rate as f32;

    // Constant DC / synthetic flat signals have 0 ZCR and no spectral oscillation
    let mut zero_crossings = 0usize;
    for w in slice.windows(2) {
        if (w[0] >= 0.0 && w[1] < 0.0) || (w[0] < 0.0 && w[1] >= 0.0) {
            zero_crossings += 1;
        }
    }
    let zcr_hz = (zero_crossings as f32 * sr) / (2.0 * slice.len() as f32);

    let vocal_freqs = [300.0_f32, 550.0, 900.0, 1400.0, 2100.0, 3000.0];
    let noise_freqs = [60.0_f32, 120.0, 4800.0, 5800.0, 6500.0, 7200.0];

    let vocal_e: f32 = vocal_freqs.iter().map(|&f| goertzel_power(slice, sr, f)).sum();
    let noise_e: f32 = noise_freqs.iter().map(|&f| goertzel_power(slice, sr, f)).sum();
    let total = vocal_e + noise_e;
    if total <= 1e-8 {
        // Pure DC/flat test vectors or ultra-low amplitude
        return 0.5;
    }

    let ratio = (vocal_e / total).clamp(0.0, 1.0);
    // Extreme ZCR (> 4400 Hz) indicates metallic hiss / white noise clicks, never voiced speech
    let zcr_penalty = if zcr_hz > 4400.0 { 0.10 } else { 1.0 };
    (ratio * zcr_penalty).clamp(0.0, 1.0)
}

/// Digital silence pre-filter (< -54 dBFS) so silent buffers never waste CPU on Whisper.
fn has_real_signal(samples: &[f32]) -> bool {
    if samples.is_empty() {
        return false;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    let rms = (sum_sq / samples.len() as f32).sqrt();
    rms >= 0.002
}

fn resample_linear(input: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if src_rate == dst_rate || input.is_empty() {
        return input.to_vec();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((input.len() as f64) / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src_pos = i as f64 * ratio;
        let idx = src_pos.floor() as usize;
        let frac = (src_pos - idx as f64) as f32;
        let a = input[idx];
        let b = input.get(idx + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn vad_enforces_hard_cap_under_continuous_loud_signal() {
        let listening = AtomicBool::new(true);
        let tts = AtomicBool::new(false);
        let barge_in = AtomicBool::new(false);
        let level = AtomicU32::new(0);
        let (tx, rx) = mpsc::channel();
        let mut speech_buf = Vec::new();
        let mut pre_roll = VecDeque::new();
        let mut vad = VadState::new();

        // Feed > 16s worth of continuous vocal-band chunks (16kHz, 1600 samples = 100ms per chunk)
        let chunk: Vec<f32> = (0..1600)
            .map(|i| 0.35_f32 * (2.0 * std::f32::consts::PI * 550.0 * i as f32 / 16_000.0).sin())
            .collect();
        for _ in 0..170 {
            process_samples(
                &chunk,
                1,
                16_000,
                &listening,
                &tts,
                &barge_in,
                &level,
                &tx,
                &mut speech_buf,
                &mut pre_roll,
                4800,
                &mut vad,
            );
        }

        // Must have finalized at least once and bounded `speech_buf` instead of growing forever
        assert!(rx.try_recv().is_ok());
        assert!(speech_buf.len() < 16_000 * 16);
    }

    #[test]
    fn spectral_vad_separates_human_formants_from_hum_and_hiss() {
        let sr = 16_000u32;
        let make_tone = |hz: f32| -> Vec<f32> {
            (0..512)
                .map(|i| 0.3 * (2.0 * std::f32::consts::PI * hz * i as f32 / sr as f32).sin())
                .collect()
        };
        let speech_like: Vec<f32> = (0..512)
            .map(|i| {
                let t = i as f32 / sr as f32;
                0.22 * (2.0 * std::f32::consts::PI * 550.0 * t).sin()
                    + 0.18 * (2.0 * std::f32::consts::PI * 1400.0 * t).sin()
            })
            .collect();
        let ac_hum = make_tone(60.0);
        let high_hiss = make_tone(6500.0);

        assert!(speech_band_score(&speech_like, sr) > 0.70);
        assert!(speech_band_score(&ac_hum, sr) < 0.20);
        assert!(speech_band_score(&high_hiss, sr) < 0.20);
    }

    #[test]
    fn barge_in_headset_flag_controls_mic_gating_during_tts() {
        let listening = AtomicBool::new(true);
        let tts = AtomicBool::new(true);
        let barge_in = AtomicBool::new(false);
        let level = AtomicU32::new(0);
        let (tx, _rx) = mpsc::channel();
        let mut speech_buf = Vec::new();
        let mut pre_roll = VecDeque::new();
        let mut vad = VadState::new();
        let vocal: Vec<f32> = (0..512)
            .map(|i| 0.4 * (2.0 * std::f32::consts::PI * 900.0 * i as f32 / 16_000.0).sin())
            .collect();

        // Default anti-eco blocks mic during TTS
        process_samples(
            &vocal,
            1,
            16_000,
            &listening,
            &tts,
            &barge_in,
            &level,
            &tx,
            &mut speech_buf,
            &mut pre_roll,
            1600,
            &mut vad,
        );
        assert!(!vad.is_speaking);

        // Enabling headset barge-in allows strong vocal signal to open utterance during TTS
        barge_in.store(true, Ordering::Relaxed);
        process_samples(
            &vocal,
            1,
            16_000,
            &listening,
            &tts,
            &barge_in,
            &level,
            &tx,
            &mut speech_buf,
            &mut pre_roll,
            1600,
            &mut vad,
        );
        assert!(vad.is_speaking);
    }
}
