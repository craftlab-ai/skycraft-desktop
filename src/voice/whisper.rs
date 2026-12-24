use anyhow::{Context, Result, anyhow};
use candle_core::{Device, IndexOp, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::whisper::{self as m, Config, audio};
use hf_hub::{Repo, RepoType, api::sync::Api};
use tokenizers::Tokenizer;

pub struct LocalWhisper {
    model_id: String,
    model: m::model::Whisper,
    tokenizer: Tokenizer,
    config: Config,
    mel_filters: Vec<f32>,
    device: Device,
    sot_token: u32,
    pt_token: u32,
    transcribe_token: u32,
    no_timestamps_token: u32,
    eot_token: u32,
}

impl LocalWhisper {
    /// Loads `openai/whisper-base` by default (significantly higher Portuguese accuracy than `tiny`,
    /// override via `SKYCRAFT_WHISPER_MODEL=tiny|base|small`), falling back cleanly to `whisper-tiny`.
    pub fn load() -> Result<Self> {
        let preferred = resolve_whisper_repo_id();
        match Self::load_repo(&preferred) {
            Ok(w) => Ok(w),
            Err(primary_err) if preferred != "openai/whisper-tiny" => {
                Self::load_repo("openai/whisper-tiny")
                    .map_err(|fallback_err| anyhow!("{primary_err} (fallback tiny: {fallback_err})"))
            }
            Err(e) => Err(e),
        }
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    fn load_repo(repo_id: &str) -> Result<Self> {
        let device = Device::Cpu;
        let api = Api::new().context("Falha ao iniciar HuggingFace Hub API")?;
        let repo = api.repo(Repo::with_revision(
            repo_id.to_string(),
            RepoType::Model,
            "main".to_string(),
        ));

        let config_path = repo
            .get("config.json")
            .context("Falha ao baixar config.json do Whisper")?;
        let tokenizer_path = repo
            .get("tokenizer.json")
            .context("Falha ao baixar tokenizer.json do Whisper")?;
        let weights_path = repo
            .get("model.safetensors")
            .context("Falha ao baixar model.safetensors do Whisper")?;

        let config_str = std::fs::read_to_string(&config_path)?;
        let config: Config = serde_json::from_str(&config_str)?;
        let tokenizer = Tokenizer::from_file(&tokenizer_path)
            .map_err(|e| anyhow!("Falha ao carregar tokenizer do Whisper: {e}"))?;

        let vb = unsafe {
            VarBuilder::from_mmaped_safetensors(&[weights_path], m::DTYPE, &device)
                .context("Falha ao mapear pesos do Whisper")?
        };
        let model = m::model::Whisper::load(&vb, config.clone())
            .context("Falha ao carregar modelo Whisper")?;

        let mel_filters = load_official_mel_filters(config.num_mel_bins);

        let token_id = |tok: &str| -> Result<u32> {
            tokenizer
                .token_to_id(tok)
                .ok_or_else(|| anyhow!("Token Whisper ausente: {tok}"))
        };

        let sot_token = token_id(m::SOT_TOKEN)?;
        let pt_token = token_id("<|pt|>")?;
        let transcribe_token = token_id(m::TRANSCRIBE_TOKEN)?;
        let no_timestamps_token = token_id(m::NO_TIMESTAMPS_TOKEN)?;
        let eot_token = token_id(m::EOT_TOKEN)?;

        Ok(Self {
            model_id: repo_id.to_string(),
            model,
            tokenizer,
            config,
            mel_filters,
            device,
            sot_token,
            pt_token,
            transcribe_token,
            no_timestamps_token,
            eot_token,
        })
    }

    /// Transcribes a 16 kHz mono f32 PCM utterance into Portuguese text.
    pub fn transcribe_pt(&mut self, pcm_16k: &[f32]) -> Result<String> {
        if pcm_16k.len() < 2400 {
            return Ok(String::new());
        }

        let cleaned_pcm = preprocess_pcm_16k(pcm_16k);
        if cleaned_pcm.len() < 2400 {
            return Ok(String::new());
        }

        // Pad or truncate raw PCM to exact 30s (480,000 samples) BEFORE computing log-mel,
        // so silence becomes true silence in log-mel space instead of 0.0 noise.
        let target_samples = m::CHUNK_LENGTH * m::SAMPLE_RATE;
        let mut padded_pcm = vec![0.0_f32; target_samples];
        let copy_len = cleaned_pcm.len().min(target_samples);
        padded_pcm[..copy_len].copy_from_slice(&cleaned_pcm[..copy_len]);

        let mel = audio::pcm_to_mel(&self.config, &padded_pcm, &self.mel_filters);
        let n_mels = self.config.num_mel_bins;
        let n_frames = (mel.len() / n_mels).min(m::N_FRAMES);

        let mut mel_window = vec![-1.0_f32; n_mels * m::N_FRAMES];
        for m_idx in 0..n_mels {
            let src_start = m_idx * (mel.len() / n_mels);
            let dst_start = m_idx * m::N_FRAMES;
            mel_window[dst_start..dst_start + n_frames]
                .copy_from_slice(&mel[src_start..src_start + n_frames]);
        }
        let mel_tensor = Tensor::from_vec(mel_window, (1, n_mels, m::N_FRAMES), &self.device)?;

        let audio_features = self.model.encoder.forward(&mel_tensor, true)?;

        let mut tokens = vec![
            self.sot_token,
            self.pt_token,
            self.transcribe_token,
            self.no_timestamps_token,
        ];
        let mut generated: Vec<u32> = Vec::new();
        let max_decode_steps = 64;
        let mut repeat_count = 0usize;
        let mut last_tok: Option<u32> = None;

        for step in 0..max_decode_steps {
            // In candle-transformers Whisper, `flush_kv_cache` caches encoder cross-attention,
            // while the decoder expects the full token sequence on each step.
            let tokens_t = Tensor::new(tokens.as_slice(), &self.device)?.unsqueeze(0)?;
            let ys = self
                .model
                .decoder
                .forward(&tokens_t, &audio_features, step == 0)?;
            let (_, seq_len, _) = ys.dims3()?;
            let logits = self
                .model
                .decoder
                .final_linear(&ys.i((..1, seq_len - 1..))?)?
                .i(0)?
                .i(0)?;

            let next_token = logits.argmax(0)?.to_scalar::<u32>()?;
            if next_token == self.eot_token {
                break;
            }
            if last_tok == Some(next_token) {
                repeat_count += 1;
                if repeat_count >= 4 {
                    break;
                }
            } else {
                last_tok = Some(next_token);
                repeat_count = 1;
            }
            tokens.push(next_token);
            generated.push(next_token);

            // Detect 2..=4 token repeating cycles (e.g. "abre o abre o abre o") and trim tail
            if let Some(cycle_len) = detect_ngram_cycle(&generated) {
                let new_len = generated.len().saturating_sub(cycle_len * 2);
                generated.truncate(new_len);
                break;
            }
        }

        let text = self
            .tokenizer
            .decode(&generated, true)
            .map_err(|e| anyhow!("Erro ao decodificar tokens Whisper: {e}"))?;

        Ok(clean_transcript(&text))
    }
}

fn detect_ngram_cycle(tokens: &[u32]) -> Option<usize> {
    for n in 2..=4 {
        if tokens.len() >= n * 3 {
            let len = tokens.len();
            let a = &tokens[len - n..len];
            let b = &tokens[len - 2 * n..len - n];
            let c = &tokens[len - 3 * n..len - 2 * n];
            if a == b && b == c {
                return Some(n);
            }
        }
    }
    None
}

fn resolve_whisper_repo_id() -> String {
    match std::env::var("SKYCRAFT_WHISPER_MODEL")
        .unwrap_or_default()
        .trim()
        .to_lowercase()
        .as_str()
    {
        "tiny" | "openai/whisper-tiny" => "openai/whisper-tiny".to_string(),
        "small" | "openai/whisper-small" => "openai/whisper-small".to_string(),
        "base" | "openai/whisper-base" | "" => "openai/whisper-base".to_string(),
        other => other.to_string(),
    }
}

/// Removes DC offset and gently normalizes quiet laptop-mic speech before Whisper log-mel
/// (capped at +21.5 dB so silence/ambient hiss is never amplified into hallucinations).
fn preprocess_pcm_16k(pcm: &[f32]) -> Vec<f32> {
    if pcm.is_empty() {
        return Vec::new();
    }
    let mean = pcm.iter().copied().sum::<f32>() / pcm.len() as f32;
    let mut out: Vec<f32> = pcm.iter().map(|&s| s - mean).collect();
    let peak = out.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    if peak > 0.004 && peak < 0.75 {
        let gain = (0.75 / peak).min(12.0);
        for s in &mut out {
            *s = (*s * gain).clamp(-1.0, 1.0);
        }
    }
    out
}

/// Strips Whisper non-speech bracket/paren/star/music annotations (`[MÚSICA DE FUNDO]`,
/// `(risos)`, `*tosse*`, `♪`) before hallucination filtering.
fn strip_whisper_annotations(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut in_star = false;
    for ch in input.chars() {
        match ch {
            '[' => bracket_depth += 1,
            ']' if bracket_depth > 0 => bracket_depth -= 1,
            '(' => paren_depth += 1,
            ')' if paren_depth > 0 => paren_depth -= 1,
            '*' => in_star = !in_star,
            '♪' | '♫' => {}
            _ if bracket_depth == 0 && paren_depth == 0 && !in_star => out.push(ch),
            _ => {}
        }
    }
    out
}

fn clean_transcript(raw: &str) -> String {
    let cleaned = strip_whisper_annotations(raw);
    let trimmed = cleaned.trim();
    if trimmed.len() < 2 {
        return String::new();
    }
    let lower = trimmed.to_lowercase();
    let stripped_punct = lower
        .trim_matches(|c: char| !c.is_alphanumeric() && !c.is_whitespace())
        .trim();
    if stripped_punct.len() < 2 {
        return String::new();
    }
    // Filter common Whisper PT-BR hallucinations & non-verbal fillers on background noise/music
    let exact_noise = [
        "obrigado",
        "obrigada",
        "obrigado por assistir",
        "obrigada por assistir",
        "legendas pela comunidade",
        "legendas por",
        "amara.org",
        "inscreva-se",
        "inscreva-se no canal",
        "música",
        "musica",
        "música de fundo",
        "musica de fundo",
        "aplausos",
        "risos",
        "silêncio",
        "silencio",
        "hmm",
        "hmmm",
        "hm",
        "hum",
        "humm",
        "uhm",
        "ahm",
        "mhm",
        "shh",
        "ah",
        "eh",
        "uh",
        "oh",
    ];
    if exact_noise.contains(&stripped_punct) {
        return String::new();
    }
    let phrase_noise = [
        "legendas pela comunidade",
        "amara.org",
        "obrigado por assistir",
        "inscreva-se no canal",
    ];
    if phrase_noise.iter().any(|p| stripped_punct.contains(p)) {
        return String::new();
    }
    // Reject repetitive gibberish (e.g. "T T T T T")
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() >= 4 {
        let single_char_words = words.iter().filter(|w| w.chars().count() <= 1).count();
        if single_char_words * 2 >= words.len() {
            return String::new();
        }
    }
    trimmed.to_string()
}

/// Loads official OpenAI Whisper `melfilters.bytes` (little-endian f32, 80 or 128 bins) when
/// present via `SKYCRAFT_MELFILTERS_PATH` or next to the executable, falling back cleanly to
/// exact Slaney-normalized `build_mel_filters` matching OpenAI's `mel_filters.npz`.
pub fn load_official_mel_filters(num_mel_bins: usize) -> Vec<f32> {
    let mut candidates = Vec::new();
    if let Ok(env_path) = std::env::var("SKYCRAFT_MELFILTERS_PATH")
        && !env_path.trim().is_empty()
    {
        candidates.push(std::path::PathBuf::from(env_path.trim()));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let fname = if num_mel_bins == 128 {
            "melfilters128.bytes"
        } else {
            "melfilters.bytes"
        };
        candidates.push(dir.join(fname));
        candidates.push(dir.join("assets").join(fname));
    }

    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path)
            && let Some(parsed) = parse_mel_filters_bytes(&bytes, num_mel_bins)
        {
            return parsed;
        }
    }

    build_mel_filters(16_000, m::N_FFT, num_mel_bins)
}

/// Parses and validates an official OpenAI `melfilters.bytes` little-endian `f32` matrix
/// of exact shape `(num_mel_bins, N_FFT / 2 + 1)`. Rejects truncated or NaN/negative matrices.
pub fn parse_mel_filters_bytes(bytes: &[u8], num_mel_bins: usize) -> Option<Vec<f32>> {
    let n_freqs = m::N_FFT / 2 + 1;
    let expected_floats = num_mel_bins.checked_mul(n_freqs)?;
    if bytes.len() != expected_floats * 4 {
        return None;
    }
    let mut out = Vec::with_capacity(expected_floats);
    for &chunk in bytes.as_chunks::<4>().0 {
        let v = f32::from_le_bytes(chunk);
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        out.push(v);
    }
    Some(out)
}

/// Generates Slaney-normalized Mel filterbank matching OpenAI Whisper / librosa.filters.mel.
fn build_mel_filters(sample_rate: usize, n_fft: usize, n_mels: usize) -> Vec<f32> {
    let n_freqs = n_fft / 2 + 1;
    let f_min = 0.0_f64;
    let f_max = (sample_rate as f64) / 2.0;

    let hz_to_mel = |hz: f64| -> f64 {
        let f_sp = 200.0 / 3.0;
        let min_log_hz = 1000.0;
        let min_log_mel = min_log_hz / f_sp;
        let logstep = (6.4_f64).ln() / 27.0;
        if hz >= min_log_hz {
            min_log_mel + (hz / min_log_hz).ln() / logstep
        } else {
            hz / f_sp
        }
    };

    let mel_to_hz = |mel: f64| -> f64 {
        let f_sp = 200.0 / 3.0;
        let min_log_hz = 1000.0;
        let min_log_mel = min_log_hz / f_sp;
        let logstep = (6.4_f64).ln() / 27.0;
        if mel >= min_log_mel {
            min_log_hz * (logstep * (mel - min_log_mel)).exp()
        } else {
            mel * f_sp
        }
    };

    let mel_min = hz_to_mel(f_min);
    let mel_max = hz_to_mel(f_max);

    let mut mel_pts = Vec::with_capacity(n_mels + 2);
    for i in 0..(n_mels + 2) {
        let m = mel_min + (mel_max - mel_min) * (i as f64) / ((n_mels + 1) as f64);
        mel_pts.push(mel_to_hz(m));
    }

    let mut fft_freqs = Vec::with_capacity(n_freqs);
    for i in 0..n_freqs {
        fft_freqs.push((sample_rate as f64) * (i as f64) / (n_fft as f64));
    }

    let mut weights = vec![0.0_f32; n_mels * n_freqs];
    for m in 0..n_mels {
        let f_left = mel_pts[m];
        let f_center = mel_pts[m + 1];
        let f_right = mel_pts[m + 2];
        let enorm = 2.0 / (f_right - f_left);

        for (k, &freq) in fft_freqs.iter().enumerate() {
            let lower = (freq - f_left) / (f_center - f_left);
            let upper = (f_right - freq) / (f_right - f_center);
            let val = lower.min(upper).max(0.0) * enorm;
            weights[m * n_freqs + k] = val as f32;
        }
    }

    weights
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_ngram_cycle_catches_repeating_loops() {
        assert_eq!(detect_ngram_cycle(&[10, 20, 10, 20, 10, 20]), Some(2));
        assert_eq!(detect_ngram_cycle(&[1, 2, 3, 1, 2, 3, 1, 2, 3]), Some(3));
        assert_eq!(detect_ngram_cycle(&[1, 2, 3, 4, 5, 6]), None);
    }

    #[test]
    fn clean_transcript_filters_hallucinations_and_gibberish() {
        assert_eq!(clean_transcript("Obrigado."), "");
        assert_eq!(clean_transcript("[MÚSICA DE FUNDO]"), "");
        assert_eq!(clean_transcript("Hmm."), "");
        assert_eq!(clean_transcript("(risos) ♪"), "");
        assert_eq!(clean_transcript("T T T T T T"), "");
        assert_eq!(clean_transcript("Abre a calculadora"), "Abre a calculadora");
        assert_eq!(clean_transcript("Aperta no vídeo."), "Aperta no vídeo.");
    }

    #[test]
    fn parse_mel_filters_bytes_validates_official_shape_and_values() {
        let generated = build_mel_filters(16_000, m::N_FFT, 80);
        assert_eq!(generated.len(), 80 * (m::N_FFT / 2 + 1));

        let mut bytes = Vec::with_capacity(generated.len() * 4);
        for &v in &generated {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        let parsed = parse_mel_filters_bytes(&bytes, 80).expect("valid 80-bin mel matrix");
        assert_eq!(parsed.len(), generated.len());
        assert!((parsed[100] - generated[100]).abs() < 1e-6);

        // Truncated buffer or wrong bin count must fail safely
        assert!(parse_mel_filters_bytes(&bytes[..100], 80).is_none());
        assert!(parse_mel_filters_bytes(&bytes, 128).is_none());
    }

    #[test]
    fn preprocess_pcm_removes_dc_and_normalizes_quiet_speech() {
        // Quiet speech (0.02 peak) riding on a 0.05 DC bias
        let raw: Vec<f32> = (0..1000)
            .map(|i| 0.05 + 0.02 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 16_000.0).sin())
            .collect();
        let cleaned = preprocess_pcm_16k(&raw);
        let mean = cleaned.iter().copied().sum::<f32>() / cleaned.len() as f32;
        let peak = cleaned.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(mean.abs() < 1e-4);
        // 0.02 * 12.0 (capped gain) = 0.24
        assert!(peak > 0.20 && peak <= 0.76);
    }
}
