use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Sender},
};
use std::time::Duration;

enum SpeakerCmd {
    Speak(String),
    Stop,
}

/// Non-blocking native Windows TTS speaker (Microsoft Maria pt-BR).
/// Supports immediate stop (barge-in / kill switch) and sets `tts_speaking` = true
/// while speaking (+ 400ms echo-tail guard) so the microphone never hears itself.
#[derive(Clone)]
pub struct VoiceSpeaker {
    tx: Sender<SpeakerCmd>,
    enabled: Arc<AtomicBool>,
    interrupt: Arc<AtomicBool>,
}

impl VoiceSpeaker {
    pub fn new(enabled: Arc<AtomicBool>, tts_speaking: Arc<AtomicBool>) -> Self {
        let (tx, rx) = mpsc::channel::<SpeakerCmd>();
        let enabled_bg = enabled.clone();
        let interrupt = Arc::new(AtomicBool::new(false));
        let interrupt_bg = interrupt.clone();

        std::thread::spawn(move || {
            let mut engine = match tts::Tts::default() {
                Ok(t) => t,
                Err(_) => return,
            };

            if let Ok(voices) = engine.voices()
                && let Some(pt_voice) = voices.into_iter().find(|v| {
                    let lang = v.language().to_string().to_lowercase();
                    let name = v.name().to_lowercase();
                    lang.contains("pt") || name.contains("maria") || name.contains("portug")
                })
            {
                let _ = engine.set_voice(&pt_voice);
            }

            while let Ok(cmd) = rx.recv() {
                match cmd {
                    SpeakerCmd::Stop => {
                        let _ = engine.stop();
                        tts_speaking.store(false, Ordering::SeqCst);
                    }
                    SpeakerCmd::Speak(text) => {
                        if !enabled_bg.load(Ordering::Relaxed) {
                            continue;
                        }
                        let clean = text.trim();
                        if clean.is_empty() {
                            continue;
                        }

                        interrupt_bg.store(false, Ordering::SeqCst);
                        tts_speaking.store(true, Ordering::SeqCst);
                        let _ = engine.speak(clean, true);

                        let start = std::time::Instant::now();
                        std::thread::sleep(Duration::from_millis(100));
                        while start.elapsed() < Duration::from_secs(18) {
                            if interrupt_bg.load(Ordering::Relaxed) {
                                let _ = engine.stop();
                                break;
                            }
                            match engine.is_speaking() {
                                Ok(true) => std::thread::sleep(Duration::from_millis(60)),
                                _ => break,
                            }
                        }
                        if !interrupt_bg.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(380));
                        }
                        tts_speaking.store(false, Ordering::SeqCst);
                    }
                }
            }
        });

        Self {
            tx,
            enabled,
            interrupt,
        }
    }

    pub fn speak(&self, text: impl Into<String>) {
        if self.enabled.load(Ordering::Relaxed) {
            let _ = self.tx.send(SpeakerCmd::Speak(text.into()));
        }
    }

    pub fn stop(&self) {
        self.interrupt.store(true, Ordering::SeqCst);
        let _ = self.tx.send(SpeakerCmd::Stop);
    }
}
