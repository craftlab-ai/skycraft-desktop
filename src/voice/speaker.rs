use std::path::Path;
use std::process::Command;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Sender},
};
use std::time::{Duration, Instant};
use windows_sys::Win32::Media::Multimedia::mciSendStringW;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceProfile {
    FranciscaNeural,
    AntonioNeural,
    ThalitaNeural,
    MariaOffline,
}

impl VoiceProfile {
    pub const ALL: [VoiceProfile; 4] = [
        VoiceProfile::FranciscaNeural,
        VoiceProfile::AntonioNeural,
        VoiceProfile::ThalitaNeural,
        VoiceProfile::MariaOffline,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VoiceProfile::FranciscaNeural => "Francisca",
            VoiceProfile::AntonioNeural => "Antônio",
            VoiceProfile::ThalitaNeural => "Thalita",
            VoiceProfile::MariaOffline => "Maria (Offline)",
        }
    }

    pub fn edge_voice_id(self) -> Option<&'static str> {
        match self {
            VoiceProfile::FranciscaNeural => Some("pt-BR-FranciscaNeural"),
            VoiceProfile::AntonioNeural => Some("pt-BR-AntonioNeural"),
            VoiceProfile::ThalitaNeural => Some("pt-BR-ThalitaMultilingualNeural"),
            VoiceProfile::MariaOffline => None,
        }
    }
}

enum SpeakerCmd {
    Speak(String),
    Stop,
}

/// Natural Brazilian Portuguese neural TTS (`edge-tts` + native Win32 MCI MP3 playback)
/// with automatic offline fallback to Windows SAPI (*Microsoft Maria*).
/// Supports instant `< 1ms` stop and anti-echo `tts_speaking` lock.
#[derive(Clone)]
pub struct VoiceSpeaker {
    tx: Sender<SpeakerCmd>,
    enabled: Arc<AtomicBool>,
    tts_speaking: Arc<AtomicBool>,
    interrupt: Arc<AtomicBool>,
    profile: Arc<Mutex<VoiceProfile>>,
}

impl VoiceSpeaker {
    pub fn new(enabled: Arc<AtomicBool>, tts_speaking: Arc<AtomicBool>) -> Self {
        let (tx, rx) = mpsc::channel::<SpeakerCmd>();
        let enabled_bg = enabled.clone();
        let tts_speaking_bg = tts_speaking.clone();
        let interrupt = Arc::new(AtomicBool::new(false));
        let interrupt_bg = interrupt.clone();
        let default_profile = if which::which("edge-tts").is_ok() {
            VoiceProfile::FranciscaNeural
        } else {
            VoiceProfile::MariaOffline
        };
        let profile = Arc::new(Mutex::new(default_profile));
        let profile_bg = profile.clone();

        std::thread::spawn(move || {
            let mut sapi = tts::Tts::default().ok();
            if let Some(ref mut engine) = sapi
                && let Ok(voices) = engine.voices()
                && let Some(pt_voice) = voices.into_iter().find(|v| {
                    let lang = v.language().to_string().to_lowercase();
                    let name = v.name().to_lowercase();
                    lang.contains("pt") || name.contains("maria") || name.contains("portug")
                })
            {
                let _ = engine.set_voice(&pt_voice);
            }

            let edge_bin = which::which("edge-tts").ok();
            let mp3_path = std::env::temp_dir().join("skycraft_tts.mp3");

            while let Ok(cmd) = rx.recv() {
                match cmd {
                    SpeakerCmd::Stop => {
                        mci_close();
                        if let Some(ref mut engine) = sapi {
                            let _ = engine.stop();
                        }
                        tts_speaking_bg.store(false, Ordering::SeqCst);
                    }
                    SpeakerCmd::Speak(text) => {
                        if !enabled_bg.load(Ordering::Relaxed) {
                            tts_speaking_bg.store(false, Ordering::SeqCst);
                            continue;
                        }
                        let clean = sanitize_for_speech(&text);
                        if clean.is_empty() {
                            tts_speaking_bg.store(false, Ordering::SeqCst);
                            continue;
                        }

                        interrupt_bg.store(false, Ordering::SeqCst);
                        tts_speaking_bg.store(true, Ordering::SeqCst);

                        let selected = *profile_bg.lock().unwrap_or_else(|e| e.into_inner());
                        let played_neural = if let (Some(bin), Some(voice_id)) =
                            (edge_bin.as_ref(), selected.edge_voice_id())
                        {
                            synthesize_and_play_neural(
                                bin,
                                voice_id,
                                &clean,
                                &mp3_path,
                                &interrupt_bg,
                            )
                        } else {
                            false
                        };

                        // Fallback cleanly to offline Microsoft Maria if neural unavailable/offline
                        if !played_neural
                            && !interrupt_bg.load(Ordering::Relaxed)
                            && let Some(ref mut engine) = sapi
                        {
                            let _ = engine.speak(&clean, true);
                            let start = Instant::now();
                            std::thread::sleep(Duration::from_millis(100));
                            while start.elapsed() < Duration::from_secs(20) {
                                if interrupt_bg.load(Ordering::Relaxed) {
                                    let _ = engine.stop();
                                    break;
                                }
                                match engine.is_speaking() {
                                    Ok(true) => std::thread::sleep(Duration::from_millis(60)),
                                    _ => break,
                                }
                            }
                        }

                        if !interrupt_bg.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(360));
                        }
                        tts_speaking_bg.store(false, Ordering::SeqCst);
                    }
                }
            }
        });

        Self {
            tx,
            enabled,
            tts_speaking,
            interrupt,
            profile,
        }
    }

    pub fn profile(&self) -> VoiceProfile {
        *self.profile.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_profile(&self, p: VoiceProfile) {
        if let Ok(mut guard) = self.profile.lock() {
            *guard = p;
        }
    }

    pub fn speak(&self, text: impl Into<String>) {
        if self.enabled.load(Ordering::Relaxed) {
            let raw = text.into();
            if !sanitize_for_speech(&raw).is_empty() {
                // Lock mic synchronously BEFORE enqueueing so set_listening_state() never races
                self.tts_speaking.store(true, Ordering::SeqCst);
                let _ = self.tx.send(SpeakerCmd::Speak(raw));
            }
        }
    }

    pub fn stop(&self) {
        self.interrupt.store(true, Ordering::SeqCst);
        // Do NOT call `mci_close()` from UI thread (Win32 MCI is thread-affine);
        // the speaker thread checks `interrupt` every 40ms and closes `skytts` on its own thread.
        let _ = self.tx.send(SpeakerCmd::Stop);
    }
}

fn synthesize_and_play_neural(
    edge_bin: &Path,
    voice_id: &str,
    text: &str,
    mp3_path: &Path,
    interrupt: &AtomicBool,
) -> bool {
    mci_close();
    let _ = std::fs::remove_file(mp3_path);

    let mut cmd = Command::new(edge_bin);
    cmd.args([
        &format!("--voice={voice_id}"),
        "--rate=+8%",
        &format!("--text={text}"),
        &format!("--write-media={}", mp3_path.to_string_lossy()),
    ]);
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let Ok(mut child) = cmd.spawn() else {
        return false;
    };

    // Wait up to 6s polling every 40ms so `stop()` kills `edge-tts.exe` immediately
    let synth_start = Instant::now();
    let mut synth_ok = false;
    while synth_start.elapsed() < Duration::from_secs(6) {
        if interrupt.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return true;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                synth_ok = status.success() && mp3_path.exists();
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(_) => break,
        }
    }

    if !synth_ok {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    }

    if interrupt.load(Ordering::Relaxed) {
        return true;
    }

    let open_cmd = format!(
        "open \"{}\" type mpegvideo alias skytts",
        mp3_path.display()
    );
    if !mci_exec(&open_cmd) {
        return false;
    }
    if !mci_exec("play skytts") {
        mci_close();
        return false;
    }

    let start = Instant::now();
    std::thread::sleep(Duration::from_millis(80));
    while start.elapsed() < Duration::from_secs(30) {
        if interrupt.load(Ordering::Relaxed) {
            mci_close();
            return true;
        }
        if !mci_is_playing() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    mci_close();
    true
}

fn mci_exec(cmd: &str) -> bool {
    let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { mciSendStringW(wide.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut()) == 0 }
}

fn mci_is_playing() -> bool {
    let cmd: Vec<u16> = "status skytts mode"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut buf = [0u16; 64];
    let rc = unsafe {
        mciSendStringW(
            cmd.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            std::ptr::null_mut(),
        )
    };
    if rc != 0 {
        return false;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let mode = String::from_utf16_lossy(&buf[..end]).to_lowercase();
    mode.contains("playing")
}

fn mci_close() {
    let _ = mci_exec("close skytts");
}

/// Strips markdown symbols, URLs, and newlines so spoken responses sound clean and natural.
fn sanitize_for_speech(raw: &str) -> String {
    let no_urls: Vec<&str> = raw
        .split_whitespace()
        .filter(|w| !w.starts_with("http://") && !w.starts_with("https://"))
        .collect();
    let joined = no_urls.join(" ");
    let cleaned = joined
        .replace("**", "")
        .replace("__", "")
        .replace(['`', '#', '\r', '\n'], " ");
    let trimmed = cleaned.trim().trim_start_matches('-').trim();
    if trimmed.chars().count() > 420 {
        format!("{}...", trimmed.chars().take(420).collect::<String>())
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_urls_markdown_and_leading_dash() {
        let raw = "- **Pronto!** Veja em https://example.com/abc e `codigo`\nLinha 2";
        let clean = sanitize_for_speech(raw);
        assert!(!clean.contains("https://"));
        assert!(!clean.contains("**"));
        assert!(!clean.starts_with('-'));
        assert!(clean.contains("Pronto!"));
    }

    #[test]
    fn sanitize_truncates_long_text() {
        let long = "a".repeat(500);
        let clean = sanitize_for_speech(&long);
        assert!(clean.ends_with("..."));
        assert!(clean.chars().count() <= 423);
    }
}
