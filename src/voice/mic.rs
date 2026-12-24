use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    mpsc::Sender,
};
use std::time::{Duration, Instant};

/// Utterance event sent from the WASAPI audio thread to the Whisper worker thread.
/// Implements Freefall's `EarlyTranscriber`: starts transcribing at 250ms silence,
/// then either confirms in 0ms (`ConfirmEarly`) or sends full audio (`Final`) if speech resumed.
pub enum MicUtterance {
    Early(Vec<f32>),
    ConfirmEarly(Vec<f32>),
    Final(Vec<f32>),
}

/// Real-time smoothed RMS level of the Windows default audio output (WASAPI loopback)
/// so YouTube videos / music / TTS playback automatically raise the mic echo threshold.
static SPEAKER_OUT_RMS_BITS: AtomicU32 = AtomicU32::new(0);
/// Monotonic timestamp (ms since process start) of the last WASAPI loopback callback.
/// Windows stops firing loopback callbacks when playback pauses, so stale RMS MUST decay to 0.
static SPEAKER_OUT_UPDATED_MS: AtomicU64 = AtomicU64::new(0);
static MONO_EPOCH: OnceLock<Instant> = OnceLock::new();

fn monotonic_ms() -> u64 {
    MONO_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Decays stale WASAPI loopback RMS back to `0.0` once playback stops and Windows ceases
/// invoking loopback callbacks, preventing the mic threshold from staying frozen high.
fn fresh_speaker_rms(raw_rms: f32, age_ms: u64) -> f32 {
    if raw_rms <= 0.0 || age_ms >= 900 {
        0.0
    } else if age_ms <= 250 {
        raw_rms
    } else {
        raw_rms * (1.0 - (age_ms - 250) as f32 / 650.0)
    }
}

fn current_speaker_rms() -> f32 {
    let updated = SPEAKER_OUT_UPDATED_MS.load(Ordering::Relaxed);
    if updated == 0 {
        return 0.0;
    }
    let age_ms = monotonic_ms().saturating_sub(updated);
    let raw = f32::from_bits(SPEAKER_OUT_RMS_BITS.load(Ordering::Relaxed));
    fresh_speaker_rms(raw, age_ms)
}

/// Continuously listens to the default Windows microphone via WASAPI (`cpal`).
/// Features:
/// - Anti-echo lock while TTS speaks + WASAPI loopback adaptive echo suppression (YouTube/music)
/// - 400ms pre-roll ring buffer (never clips the first syllable)
/// - Adaptive ambient noise floor + Noise Escape (constant fan/cooler noise never hangs VAD)
/// - Digital silence pre-filter (< -54 dBFS)
/// - EarlyTranscriber speculative trigger
pub struct MicListener {
    _stream: cpal::Stream,
    _loopback_stream: Option<cpal::Stream>,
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
        let pre_roll_cap = ((sample_rate as usize) * 400) / 1000;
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

        let loopback_stream = start_wasapi_loopback_monitor(&host);

        Ok(Self {
            _stream: stream,
            _loopback_stream: loopback_stream,
        })
    }
}

/// Starts a lightweight WASAPI loopback input stream on the default Windows audio output device
/// to measure system playback RMS (YouTube, music, TTS) for adaptive echo suppression.
fn start_wasapi_loopback_monitor(host: &cpal::Host) -> Option<cpal::Stream> {
    let out_dev = host.default_output_device()?;
    let cfg = out_dev.default_output_config().ok()?;
    let update_rms = |rms: f32| {
        let prev = f32::from_bits(SPEAKER_OUT_RMS_BITS.load(Ordering::Relaxed));
        // Fast attack (catch sudden video/music bursts), smooth release (cover room reverb tail)
        let next = if rms > prev {
            rms
        } else {
            prev * 0.82 + rms * 0.18
        };
        SPEAKER_OUT_RMS_BITS.store(next.to_bits(), Ordering::Relaxed);
        SPEAKER_OUT_UPDATED_MS.store(monotonic_ms().max(1), Ordering::Relaxed);
    };

    let stream = match cfg.sample_format() {
        cpal::SampleFormat::F32 => out_dev
            .build_input_stream(
                &cfg.into(),
                move |data: &[f32], _| {
                    if !data.is_empty() {
                        let sum_sq: f32 = data.iter().map(|&s| s * s).sum();
                        update_rms((sum_sq / data.len() as f32).sqrt());
                    }
                },
                |_| {
                    SPEAKER_OUT_RMS_BITS.store(0.0_f32.to_bits(), Ordering::Relaxed);
                },
                None,
            )
            .ok()?,
        cpal::SampleFormat::I16 => out_dev
            .build_input_stream(
                &cfg.into(),
                move |data: &[i16], _| {
                    if !data.is_empty() {
                        let sum_sq: f32 = data
                            .iter()
                            .map(|&s| {
                                let v = s as f32 / i16::MAX as f32;
                                v * v
                            })
                            .sum();
                        update_rms((sum_sq / data.len() as f32).sqrt());
                    }
                },
                |_| {
                    SPEAKER_OUT_RMS_BITS.store(0.0_f32.to_bits(), Ordering::Relaxed);
                },
                None,
            )
            .ok()?,
        _ => return None,
    };
    stream.play().ok()?;
    Some(stream)
}

/// Computes effective VAD threshold combining ambient noise floor, TTS barge-in guard,
/// and WASAPI loopback speaker energy (suppressing YouTube/music bleed into the mic).
fn effective_echo_threshold(base_threshold: f32, tts_active: bool, speaker_rms: f32) -> f32 {
    let mut thr = if tts_active {
        (base_threshold * 1.45).max(0.022)
    } else {
        base_threshold
    };
    if speaker_rms > 0.012 {
        let echo_guard = if tts_active {
            (speaker_rms * 0.70).min(0.22)
        } else {
            (speaker_rms * 0.45).min(0.16)
        };
        thr = thr.max(echo_guard);
    }
    thr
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
            noise_floor: 0.005,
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

    let mono = downmix_and_remove_dc(interleaved, channels.max(1));

    let rms = if mono.is_empty() {
        0.0
    } else {
        let sum_sq: f32 = mono.iter().map(|&s| s * s).sum();
        (sum_sq / mono.len() as f32).sqrt()
    };

    let prev_base_threshold = (vad.noise_floor * 2.15).max(0.0085);
    if !vad.is_speaking && rms < prev_base_threshold * 1.15 {
        // Asymmetric adaptive noise floor: drops fast in quiet rooms, rises slowly in ambient noise,
        // and NEVER absorbs speech spikes above threshold.
        let alpha = if rms < vad.noise_floor { 0.08 } else { 0.008 };
        vad.noise_floor = (vad.noise_floor * (1.0 - alpha) + rms * alpha).clamp(0.0015, 0.025);
    }
    let base_threshold = (vad.noise_floor * 2.15).max(0.0085);
    let speaker_rms = current_speaker_rms();
    let dynamic_threshold = effective_echo_threshold(base_threshold, tts_active, speaker_rms);

    let visual_level = ((rms - vad.noise_floor).max(0.0) * 20.0).clamp(0.0, 1.0);
    mic_level_bits.store(visual_level.to_bits(), Ordering::Relaxed);

    let now = Instant::now();
    let early_silence = Duration::from_millis(500);
    let final_silence = Duration::from_millis(820);
    let min_speech_dur = Duration::from_millis(220);
    let max_speech_dur = Duration::from_secs(15);

    // Spectral speech-band probability (160–3400Hz vocal band vs. 50/60Hz AC hum & ultrasonic hiss).
    // Only reject opening a NEW utterance on clearly non-vocal hum/hiss.
    let spectral_ok = vad.is_speaking || speech_band_score(&mono, sample_rate) >= 0.16;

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
        let fallback_pcm = if !speech_buf.is_empty() && has_real_signal(speech_buf) {
            resample_linear(speech_buf, sample_rate, 16_000)
        } else {
            Vec::new()
        };
        let _ = utterance_tx.send(MicUtterance::ConfirmEarly(fallback_pcm));
    } else if !speech_buf.is_empty() && has_real_signal(speech_buf) {
        let pcm_16k = resample_linear(speech_buf, sample_rate, 16_000);
        let _ = utterance_tx.send(MicUtterance::Final(pcm_16k));
    }
    speech_buf.clear();
    vad.reset_utterance();
}

/// Phase-safe mono downmix + DC offset removal for Windows Realtek/USB mic arrays.
/// Avoids the -6 dB drop when one stereo channel is silent and avoids phase cancellation.
fn downmix_and_remove_dc(interleaved: &[f32], ch: usize) -> Vec<f32> {
    let frames = interleaved.len() / ch;
    if frames == 0 {
        return Vec::new();
    }
    let mut mono = Vec::with_capacity(frames);
    if ch == 1 {
        mono.extend_from_slice(&interleaved[..frames]);
    } else if ch == 2 {
        let pairs = interleaved.as_chunks::<2>().0;
        let mut e0 = 0.0_f32;
        let mut e1 = 0.0_f32;
        let mut dot = 0.0_f32;
        for f in pairs {
            e0 += f[0] * f[0];
            e1 += f[1] * f[1];
            dot += f[0] * f[1];
        }
        if e1 < e0 * 0.25 {
            for f in pairs {
                mono.push(f[0]);
            }
        } else if e0 < e1 * 0.25 {
            for f in pairs {
                mono.push(f[1]);
            }
        } else if dot < 0.0 {
            let best = usize::from(e1 > e0);
            for f in pairs {
                mono.push(f[best]);
            }
        } else {
            for f in pairs {
                mono.push((f[0] + f[1]) * 0.5);
            }
        }
    } else {
        for f in interleaved.chunks_exact(ch) {
            let s = f.iter().copied().sum::<f32>() / ch as f32;
            mono.push(s);
        }
    }

    let mean = mono.iter().copied().sum::<f32>() / mono.len() as f32;
    if mean.abs() > 1e-6 {
        for s in &mut mono {
            *s -= mean;
        }
    }
    mono
}

/// Windowed Goertzel single-frequency power estimator (Hann window prevents low-frequency leakage).
fn goertzel_power(samples: &[f32], sample_rate: f32, target_hz: f32) -> f32 {
    let n = samples.len();
    if n < 16 || target_hz <= 0.0 || target_hz >= sample_rate * 0.48 {
        return 0.0;
    }
    let omega = 2.0 * std::f32::consts::PI * target_hz / sample_rate;
    let coeff = 2.0 * omega.cos();
    let inv_n = 2.0 * std::f32::consts::PI / (n.saturating_sub(1).max(1) as f32);
    let mut s0;
    let mut s1 = 0.0_f32;
    let mut s2 = 0.0_f32;
    for (i, &x) in samples.iter().enumerate() {
        let hann = 0.5 * (1.0 - (inv_n * i as f32).cos());
        s0 = x * hann + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    (power / (n as f32)).max(0.0)
}

/// Computes a `[0.0, 1.0]` speech-likelihood score combining windowed Goertzel vocal-band energy
/// (140–3000 Hz, including male F0 fundamentals and formants) against pure 50/60 Hz AC hum and
/// high-frequency hiss (5800–7600 Hz), plus zero-crossing-rate (ZCR) sanity bounds.
pub fn speech_band_score(samples: &[f32], sample_rate: u32) -> f32 {
    if samples.len() < 32 || sample_rate < 8_000 {
        return 1.0;
    }
    // At 44.1/48 kHz a 512-sample chunk is only ~10.6ms (94 Hz bin width), which smears 60 Hz hum
    // into male voice F0 (100-160 Hz). Cap analysis window at ~32ms (<= 1536 samples at 48 kHz)
    // and remove DC so spectral separation stays accurate at all Windows WASAPI sample rates.
    let max_win = ((sample_rate as usize) * 32 / 1000).clamp(256, 1536);
    let raw_slice = if samples.len() > max_win {
        &samples[samples.len() - max_win..]
    } else {
        samples
    };
    let sr = sample_rate as f32;
    let window_ms = (raw_slice.len() as f32 * 1000.0) / sr;

    let mut zero_crossings = 0usize;
    for w in raw_slice.windows(2) {
        if (w[0] >= 0.0 && w[1] < 0.0) || (w[0] < 0.0 && w[1] >= 0.0) {
            zero_crossings += 1;
        }
    }
    let zcr_hz = (zero_crossings as f32 * sr) / (2.0 * raw_slice.len() as f32);

    // On very short WASAPI callbacks (< 18ms, e.g. 480 samples @ 48kHz), 60 Hz cannot be cleanly
    // resolved from male F0 (100-150 Hz); only reject obvious ultrasonic hiss via ZCR/high freqs.
    let vocal_freqs = [140.0_f32, 240.0, 420.0, 700.0, 1150.0, 1800.0, 2700.0];
    let high_noise_freqs = [5800.0_f32, 6600.0, 7400.0];
    let low_hum_freqs = [50.0_f32, 60.0];

    let vocal_e: f32 = vocal_freqs
        .iter()
        .map(|&f| goertzel_power(raw_slice, sr, f))
        .sum();
    let mut noise_e: f32 = high_noise_freqs
        .iter()
        .map(|&f| goertzel_power(raw_slice, sr, f))
        .sum();
    if window_ms >= 18.0 {
        noise_e += low_hum_freqs
            .iter()
            .map(|&f| goertzel_power(raw_slice, sr, f))
            .sum::<f32>();
    }
    let total = vocal_e + noise_e;
    if total <= 1e-8 {
        // Pure DC/flat test vectors or ultra-low amplitude
        return 0.5;
    }

    let ratio = (vocal_e / total).clamp(0.0, 1.0);
    // Extreme ZCR (> 5200 Hz) indicates metallic/white-noise hiss, not voiced speech
    let zcr_penalty = if zcr_hz > 5200.0 { 0.25 } else { 1.0 };
    (ratio * zcr_penalty).clamp(0.0, 1.0)
}

/// Digital silence pre-filter (< -58 dBFS) so silent buffers never waste CPU on Whisper.
fn has_real_signal(samples: &[f32]) -> bool {
    if samples.is_empty() {
        return false;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    let rms = (sum_sq / samples.len() as f32).sqrt();
    rms >= 0.0012
}

/// Anti-aliased resampler to 16 kHz: uses boxcar decimation averaging when downsampling
/// (e.g. 48 kHz -> 16 kHz) so ultrasonic noise does not alias into the Whisper voice band.
fn resample_linear(input: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if src_rate == dst_rate || input.is_empty() {
        return input.to_vec();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((input.len() as f64) / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    if src_rate > dst_rate {
        for i in 0..out_len {
            let start = (i as f64 * ratio).floor() as usize;
            let end = (((i + 1) as f64 * ratio).ceil() as usize).min(input.len());
            if end > start {
                let sum: f32 = input[start..end].iter().copied().sum();
                out.push(sum / (end - start) as f32);
            } else {
                out.push(input[start.min(input.len() - 1)]);
            }
        }
    } else {
        for i in 0..out_len {
            let src_pos = i as f64 * ratio;
            let idx = src_pos.floor() as usize;
            let frac = (src_pos - idx as f64) as f32;
            let a = input[idx];
            let b = input.get(idx + 1).copied().unwrap_or(a);
            out.push(a + (b - a) * frac);
        }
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
    fn male_voice_at_48khz_and_single_channel_stereo_are_detected() {
        // Male voice fundamental (125 Hz) + harmonics at Windows WASAPI 48 kHz (10ms = 480 samples)
        let sr = 48_000u32;
        let male_48k: Vec<f32> = (0..480)
            .map(|i| {
                let t = i as f32 / sr as f32;
                0.025 * (2.0 * std::f32::consts::PI * 125.0 * t).sin()
                    + 0.012 * (2.0 * std::f32::consts::PI * 250.0 * t).sin()
                    + 0.008 * (2.0 * std::f32::consts::PI * 500.0 * t).sin()
            })
            .collect();
        assert!(speech_band_score(&male_48k, sr) >= 0.40);

        // Stereo mic with dead right channel must NOT suffer -6 dB drop
        let mut stereo = Vec::with_capacity(male_48k.len() * 2);
        for &s in &male_48k {
            stereo.push(s);
            stereo.push(0.0);
        }
        let mono = downmix_and_remove_dc(&stereo, 2);
        assert_eq!(mono.len(), male_48k.len());
        let rms_in = (male_48k.iter().map(|s| s * s).sum::<f32>() / male_48k.len() as f32).sqrt();
        let rms_out = (mono.iter().map(|s| s * s).sum::<f32>() / mono.len() as f32).sqrt();
        assert!((rms_out - rms_in).abs() < 0.002);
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

    #[test]
    fn wasapi_loopback_echo_guard_raises_threshold_during_playback() {
        let quiet = effective_echo_threshold(0.010, false, 0.0);
        assert!((quiet - 0.010).abs() < 1e-5);
        // Loud YouTube playback raises threshold so background video does not trigger mic
        let youtube = effective_echo_threshold(0.010, false, 0.15);
        assert!(youtube > 0.06);
        let tts_echo = effective_echo_threshold(0.010, true, 0.15);
        assert!(tts_echo >= 0.10);

        // Once WASAPI loopback stops firing callbacks after media pause, RMS decays cleanly to 0
        assert!((fresh_speaker_rms(0.25, 100) - 0.25).abs() < 1e-5);
        assert!(fresh_speaker_rms(0.25, 575) > 0.05 && fresh_speaker_rms(0.25, 575) < 0.20);
        assert_eq!(fresh_speaker_rms(0.25, 950), 0.0);
    }
}
