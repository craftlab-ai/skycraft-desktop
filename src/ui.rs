use crate::agent::{self, AgentEvent};
use crate::cursor_overlay;
use crate::providers::{
    self, ProviderKind,
    antigravity::{self, AgyModel},
};
use crate::safety::SafetyGuard;
use crate::voice::{
    mic::{MicListener, MicUtterance},
    speaker::{self, VoiceProfile, VoiceSpeaker},
    whisper::LocalWhisper,
};
use crate::win_hooks;
use chrono::Local;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
    mpsc::{self, Receiver, Sender},
};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

const ORB_WINDOW_SIZE: [f32; 2] = [190.0, 155.0];
const MENU_WINDOW_SIZE: [f32; 2] = [395.0, 455.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OrbState {
    LoadingModel,
    Listening,
    Muted,
    Transcribing,
    Thinking,
    Acting,
    Confirming,
    Error,
}

pub struct SkycraftOrbApp {
    rt: Arc<Runtime>,
    guard: SafetyGuard,
    provider: ProviderKind,
    provider_status: [(ProviderKind, bool); 4],
    agy_auth_status: String,
    orb_state: OrbState,
    caption: String,
    last_transcript: String,
    conversation_memory: Vec<String>,
    logs: Vec<String>,
    tx: Sender<(u64, AgentEvent)>,
    rx: Receiver<(u64, AgentEvent)>,
    active_run_id: u64,
    listening_enabled: Arc<AtomicBool>,
    tts_speaking: Arc<AtomicBool>,
    agent_acting: Arc<AtomicBool>,
    mic_level_bits: Arc<AtomicU32>,
    smooth_level: f32,
    tts_enabled: Arc<AtomicBool>,
    speaker: VoiceSpeaker,
    _mic_listener: Option<MicListener>,
    _hotkey_manager: Option<GlobalHotKeyManager>,
    toggle_hotkey_id: Option<u32>,
    kill_hotkey_id: Option<u32>,
    abort_hotkey_id: Option<u32>,
    menu_open: bool,
    model_ready: bool,
    user_muted: bool,
    error_since: Option<Instant>,
    last_esc_press: Option<Instant>,
    confirm_shown_at: Option<Instant>,
    pending_confirm: Option<(String, oneshot::Sender<bool>)>,
}

impl SkycraftOrbApp {
    pub fn new(
        egui_ctx: egui::Context,
        rt: Arc<Runtime>,
        guard: SafetyGuard,
        hotkey_manager: Option<GlobalHotKeyManager>,
        toggle_hotkey_id: Option<u32>,
        kill_hotkey_id: Option<u32>,
        abort_hotkey_id: Option<u32>,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<(u64, AgentEvent)>();
        let listening_enabled = Arc::new(AtomicBool::new(false));
        let tts_speaking = Arc::new(AtomicBool::new(false));
        let agent_acting = Arc::new(AtomicBool::new(false));
        let mic_level_bits = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let tts_enabled = Arc::new(AtomicBool::new(true));
        let speaker = VoiceSpeaker::new(tts_enabled.clone(), tts_speaking.clone());

        // Install Win32 EVENT_TAG human-interrupt hooks (touching mouse/keyboard aborts agent!)
        win_hooks::start_human_interrupt_hooks(agent_acting.clone(), guard.clone());
        // Prepare click-through Skycraft cursor overlay (excluded from screenshots)
        cursor_overlay::ensure_started();

        let provider_status = [
            (
                ProviderKind::Antigravity,
                ProviderKind::Antigravity.detect_binary().is_some(),
            ),
            (
                ProviderKind::Claude,
                ProviderKind::Claude.detect_binary().is_some(),
            ),
            (
                ProviderKind::Codex,
                ProviderKind::Codex.detect_binary().is_some(),
            ),
            (
                ProviderKind::Gemini,
                ProviderKind::Gemini.detect_binary().is_some(),
            ),
        ];

        let provider = provider_status
            .iter()
            .find(|(_, ok)| *ok)
            .map(|(p, _)| *p)
            .unwrap_or(ProviderKind::Antigravity);

        // Initialize local Windows app index (Start Menu, Desktop, Registry, UWP Store) in background
        crate::app_index::init_background();

        let mut logs = Vec::new();
        logs.push(format!(
            "[{}] Skycraft Orb iniciado ({}) | Índice local: {} apps",
            Local::now().format("%H:%M:%S"),
            provider.label(),
            crate::app_index::indexed_app_count()
        ));

        // Pre-warm Antigravity (`agy.exe`) and check real subscription status (`agy usage`)
        if let Some(agy_bin) = ProviderKind::Antigravity.detect_binary() {
            let agy_bin_warm = agy_bin.clone();
            rt.spawn(async move {
                providers::antigravity::prewarm_session(&agy_bin_warm).await;
            });

            let tx_auth = tx.clone();
            let ctx_auth = egui_ctx.clone();
            rt.spawn(async move {
                let status = antigravity::check_auth_status(&agy_bin).await;
                let _ = tx_auth.send((0, AgentEvent::AuthStatus(status)));
                ctx_auth.request_repaint();
            });
        }

        // Start continuous microphone listener (WASAPI + anti-echo + EarlyTranscriber)
        let (utterance_tx, utterance_rx) = mpsc::channel::<MicUtterance>();
        let mic_listener = match MicListener::start(
            listening_enabled.clone(),
            tts_speaking.clone(),
            mic_level_bits.clone(),
            utterance_tx,
        ) {
            Ok(m) => Some(m),
            Err(e) => {
                logs.push(format!("ERRO microfone: {e}"));
                None
            }
        };

        // Background thread: load Whisper-tiny (Portuguese) with speculative EarlyTranscriber
        let tx_voice = tx.clone();
        let ctx_voice = egui_ctx.clone();
        let listening_voice = listening_enabled.clone();
        std::thread::spawn(move || {
            let _ = tx_voice.send((0, AgentEvent::VoiceLoading("Carregando voz...".into())));
            ctx_voice.request_repaint();

            match LocalWhisper::load() {
                Ok(mut whisper) => {
                    let _ = tx_voice.send((0, AgentEvent::VoiceReady));
                    ctx_voice.request_repaint();

                    let mut cached_early: Option<String> = None;

                    while let Ok(chunk) = utterance_rx.recv() {
                        match chunk {
                            MicUtterance::Early(pcm_16k) => {
                                if !listening_voice.load(Ordering::Relaxed) {
                                    cached_early = None;
                                    continue;
                                }
                                cached_early = whisper.transcribe_pt(&pcm_16k).ok();
                            }
                            MicUtterance::ConfirmEarly => {
                                if !listening_voice.load(Ordering::Relaxed) {
                                    cached_early = None;
                                    continue;
                                }
                                if let Some(text) = cached_early.take()
                                    && !text.is_empty()
                                {
                                    let _ = tx_voice.send((0, AgentEvent::VoiceTranscript(text)));
                                    ctx_voice.request_repaint();
                                }
                            }
                            MicUtterance::Final(pcm_16k) => {
                                cached_early = None;
                                if !listening_voice.load(Ordering::Relaxed) {
                                    continue;
                                }
                                let _ = tx_voice.send((0, AgentEvent::VoiceTranscribing));
                                ctx_voice.request_repaint();

                                match whisper.transcribe_pt(&pcm_16k) {
                                    Ok(text) if !text.is_empty() => {
                                        if listening_voice.load(Ordering::Relaxed) {
                                            let _ = tx_voice
                                                .send((0, AgentEvent::VoiceTranscript(text)));
                                        } else {
                                            let _ = tx_voice.send((0, AgentEvent::VoiceReady));
                                        }
                                        ctx_voice.request_repaint();
                                    }
                                    Ok(_) => {
                                        let _ = tx_voice.send((0, AgentEvent::VoiceReady));
                                        ctx_voice.request_repaint();
                                    }
                                    Err(e) => {
                                        let _ = tx_voice.send((
                                            0,
                                            AgentEvent::Error(format!("Erro Whisper: {e}")),
                                        ));
                                        ctx_voice.request_repaint();
                                    }
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    let _ = tx_voice.send((
                        0,
                        AgentEvent::Error(format!("Falha ao carregar Whisper: {e}")),
                    ));
                    ctx_voice.request_repaint();
                }
            }
        });

        Self {
            rt,
            guard,
            provider,
            provider_status,
            agy_auth_status: "Verificando assinatura Antigravity...".to_string(),
            orb_state: OrbState::LoadingModel,
            caption: "Carregando voz...".to_string(),
            last_transcript: String::new(),
            conversation_memory: Vec::new(),
            logs,
            tx,
            rx,
            active_run_id: 0,
            listening_enabled,
            tts_speaking,
            agent_acting,
            mic_level_bits,
            smooth_level: 0.0,
            tts_enabled,
            speaker,
            _mic_listener: mic_listener,
            _hotkey_manager: hotkey_manager,
            toggle_hotkey_id,
            kill_hotkey_id,
            abort_hotkey_id,
            menu_open: false,
            model_ready: false,
            user_muted: false,
            error_since: None,
            last_esc_press: None,
            confirm_shown_at: None,
            pending_confirm: None,
        }
    }

    fn push_log(&mut self, msg: impl Into<String>) {
        let ts = Local::now().format("%H:%M:%S");
        self.logs.push(format!("[{ts}] {}", msg.into()));
        if self.logs.len() > 120 {
            self.logs.drain(0..30);
        }
    }

    /// True only while an agent run is actively thinking, acting, or awaiting confirmation.
    /// Does NOT include `OrbState::Transcribing` so Whisper's `VoiceTranscript` / `VoiceReady`
    /// events are never discarded.
    fn is_agent_busy(&self) -> bool {
        matches!(
            self.orb_state,
            OrbState::Thinking | OrbState::Acting | OrbState::Confirming
        )
    }

    fn is_busy(&self) -> bool {
        self.orb_state == OrbState::Transcribing || self.is_agent_busy()
    }

    fn abort_everything(&mut self, reason: &str) {
        self.active_run_id = self.active_run_id.wrapping_add(1);
        self.speaker.stop();
        self.agent_acting.store(false, Ordering::SeqCst);
        self.guard.trigger_kill();
        cursor_overlay::hide();
        self.confirm_shown_at = None;
        if let Some((_, tx)) = self.pending_confirm.take() {
            let _ = tx.send(false);
        }
        self.push_log(reason);
        self.set_listening_state();
    }

    fn set_listening_state(&mut self) {
        if !self.model_ready {
            self.listening_enabled.store(false, Ordering::SeqCst);
            self.orb_state = OrbState::LoadingModel;
            return;
        }
        if self.user_muted {
            self.listening_enabled.store(false, Ordering::SeqCst);
            self.orb_state = OrbState::Muted;
            self.caption = "Pausado".to_string();
        } else {
            self.listening_enabled.store(true, Ordering::SeqCst);
            self.orb_state = OrbState::Listening;
            self.caption = "Ouvindo...".to_string();
        }
    }

    fn trigger_voice_goal(&mut self, goal: String, ctx: &egui::Context) {
        self.active_run_id = self.active_run_id.wrapping_add(1);
        let run_id = self.active_run_id;
        self.last_transcript = goal.clone();
        self.listening_enabled.store(false, Ordering::SeqCst);
        self.agent_acting.store(false, Ordering::SeqCst);
        // Fork an isolated generation guard so any older in-flight run stays permanently killed
        let run_guard = self.guard.start_new_run();
        self.orb_state = OrbState::Thinking;
        self.caption = "Pensando...".to_string();

        let provider = self.provider;
        let memory = self.conversation_memory.clone();
        let acting = self.agent_acting.clone();
        let tx = self.tx.clone();
        let egui_ctx = ctx.clone();

        self.rt.spawn(async move {
            agent::run_goal(
                run_id, goal, provider, 12, memory, run_guard, acting, tx, egui_ctx,
            )
            .await;
        });
    }

    fn toggle_orb_click(&mut self) {
        if self.pending_confirm.is_some() {
            // Freefall-style 500ms approve settle: ignore accidental in-flight clicks
            if let Some(shown_at) = self.confirm_shown_at
                && shown_at.elapsed() < Duration::from_millis(500)
            {
                return;
            }
            if let Some((prompt, tx)) = self.pending_confirm.take() {
                self.confirm_shown_at = None;
                self.speaker.stop();
                let _ = tx.send(true);
                self.orb_state = OrbState::Acting;
                self.caption = "Confirmado!".to_string();
                self.push_log(format!("Aprovado pelo clique: {prompt}"));
                return;
            }
        }
        if self.tts_speaking.load(Ordering::Relaxed) {
            self.speaker.stop();
            self.set_listening_state();
            return;
        }
        if self.is_busy() {
            self.abort_everything("Interrompido pelo clique na bolinha.");
        } else if self.model_ready {
            self.user_muted = !self.user_muted;
            self.set_listening_state();
        }
    }

    fn set_menu_open(&mut self, open: bool, ctx: &egui::Context) {
        if self.menu_open == open {
            return;
        }
        if open {
            // Re-scan installed CLIs dynamically whenever the user opens the menu
            self.provider_status = [
                (
                    ProviderKind::Antigravity,
                    ProviderKind::Antigravity.detect_binary().is_some(),
                ),
                (
                    ProviderKind::Claude,
                    ProviderKind::Claude.detect_binary().is_some(),
                ),
                (
                    ProviderKind::Codex,
                    ProviderKind::Codex.detect_binary().is_some(),
                ),
                (
                    ProviderKind::Gemini,
                    ProviderKind::Gemini.detect_binary().is_some(),
                ),
            ];
            // Re-check real Antigravity login/quota status whenever the menu opens
            if let Some(agy_bin) = ProviderKind::Antigravity.detect_binary() {
                let tx_auth = self.tx.clone();
                let ctx_auth = ctx.clone();
                self.rt.spawn(async move {
                    let status = antigravity::check_auth_status(&agy_bin).await;
                    let _ = tx_auth.send((0, AgentEvent::AuthStatus(status)));
                    ctx_auth.request_repaint();
                });
            }
        }
        self.menu_open = open;
        let target = if open {
            MENU_WINDOW_SIZE
        } else {
            ORB_WINDOW_SIZE
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::from(target)));
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok((ev_run_id, ev)) = self.rx.try_recv() {
            // Ignore stale events from previously cancelled runs
            if ev_run_id != 0 && ev_run_id != self.active_run_id {
                continue;
            }
            match ev {
                AgentEvent::VoiceLoading(msg) => {
                    self.orb_state = OrbState::LoadingModel;
                    self.caption = msg;
                }
                AgentEvent::VoiceReady => {
                    let first_ready = !self.model_ready;
                    self.model_ready = true;
                    if !self.is_agent_busy() {
                        self.set_listening_state();
                    }
                    if first_ready {
                        self.push_log("Whisper pt-BR pronto! Pode falar.");
                        self.speaker.speak("Skycraft pronto. Pode falar.");
                    }
                }
                AgentEvent::VoiceTranscribing => {
                    if !self.is_agent_busy() && !self.user_muted {
                        self.orb_state = OrbState::Transcribing;
                        self.caption = "Entendendo...".to_string();
                    }
                }
                AgentEvent::VoiceTranscript(text) => {
                    if self.is_agent_busy() || self.user_muted {
                        continue;
                    }
                    self.push_log(format!("Você disse: \"{text}\""));
                    self.trigger_voice_goal(text, ctx);
                }
                AgentEvent::AuthStatus(status) => {
                    self.agy_auth_status = status;
                }
                AgentEvent::Thinking(msg) => {
                    self.orb_state = OrbState::Thinking;
                    self.caption = msg;
                }
                AgentEvent::Acting(msg) => {
                    self.orb_state = OrbState::Acting;
                    self.caption = truncate(&msg, 22);
                }
                AgentEvent::ConfirmationRequired { prompt, respond_tx } => {
                    self.orb_state = OrbState::Confirming;
                    self.caption = "Confirmar? (Clique)".to_string();
                    self.confirm_shown_at = Some(Instant::now());
                    self.push_log(format!("CONFIRMAÇÃO NECESSÁRIA: {prompt}"));
                    self.speaker.speak(format!(
                        "Confirma {prompt}? Clique na bolinha para aprovar, ou aperte Alt Esc para cancelar."
                    ));
                    self.pending_confirm = Some((prompt, respond_tx));
                }
                AgentEvent::Log(l) => self.push_log(l),
                AgentEvent::Finished(msg) => {
                    self.push_log(format!("Concluído: {msg}"));
                    if !self.last_transcript.is_empty() {
                        self.conversation_memory.push(format!(
                            "Usuário disse: \"{}\" -> Assistente respondeu: \"{}\"",
                            self.last_transcript, msg
                        ));
                        if self.conversation_memory.len() > 6 {
                            self.conversation_memory.remove(0);
                        }
                    }
                    self.speaker.speak(msg);
                    self.error_since = None;
                    self.set_listening_state();
                }
                AgentEvent::Error(err) => {
                    self.push_log(format!("ERRO: {err}"));
                    self.orb_state = OrbState::Error;
                    self.caption = "Erro".to_string();
                    self.error_since = Some(Instant::now());
                    if self.model_ready && !self.user_muted {
                        self.listening_enabled.store(true, Ordering::SeqCst);
                    }
                }
            }
        }

        // Auto-recover from Error orb state back to Listening after 3 seconds
        if self.orb_state == OrbState::Error
            && let Some(since) = self.error_since
            && since.elapsed() >= Duration::from_secs(3)
        {
            self.error_since = None;
            self.set_listening_state();
        }

        while let Ok(hk) = GlobalHotKeyEvent::receiver().try_recv() {
            if hk.state != HotKeyState::Pressed {
                continue;
            }
            if Some(hk.id) == self.kill_hotkey_id || Some(hk.id) == self.abort_hotkey_id {
                self.abort_everything("Abortado pelo atalho de emergência!");
            } else if Some(hk.id) == self.toggle_hotkey_id {
                self.toggle_orb_click();
            }
        }

        // Double-Esc when orb window has focus immediately aborts TTS + actions
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            let now = Instant::now();
            if let Some(prev) = self.last_esc_press
                && now.duration_since(prev) <= Duration::from_millis(600)
            {
                self.last_esc_press = None;
                self.abort_everything("Abortado por duplo Esc!");
            } else {
                self.last_esc_press = Some(now);
            }
        }
    }

    fn draw_orb(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let desired = Vec2::new(170.0, 128.0);
        let (rect, response) = ui.allocate_exact_size(desired, Sense::click_and_drag());

        if response.dragged() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if response.clicked() {
            self.toggle_orb_click();
        }
        if response.secondary_clicked() {
            self.set_menu_open(!self.menu_open, ctx);
        }

        let painter = ui.painter();
        let t = ctx.input(|i| i.time) as f32;
        let raw_level = f32::from_bits(self.mic_level_bits.load(Ordering::Relaxed));
        // Asymmetric Freefall-style smoothing: fast attack (40ms) / smooth release (180ms)
        if raw_level > self.smooth_level {
            self.smooth_level = self.smooth_level * 0.55 + raw_level * 0.45;
        } else {
            self.smooth_level = self.smooth_level * 0.88 + raw_level * 0.12;
        }

        let center = Pos2::new(rect.center().x, rect.top() + 56.0);

        let (primary, secondary, glow) = match self.orb_state {
            OrbState::LoadingModel => (
                Color32::from_rgb(90, 150, 255),
                Color32::from_rgb(155, 195, 255),
                Color32::from_rgba_unmultiplied(90, 150, 255, 55),
            ),
            OrbState::Listening => (
                Color32::from_rgb(45, 175, 255),
                Color32::from_rgb(135, 225, 255),
                Color32::from_rgba_unmultiplied(45, 175, 255, 75),
            ),
            OrbState::Muted => (
                Color32::from_rgb(80, 92, 115),
                Color32::from_rgb(125, 138, 162),
                Color32::from_rgba_unmultiplied(80, 92, 115, 35),
            ),
            OrbState::Transcribing => (
                Color32::from_rgb(38, 210, 200),
                Color32::from_rgb(145, 245, 238),
                Color32::from_rgba_unmultiplied(38, 210, 200, 80),
            ),
            OrbState::Thinking => (
                Color32::from_rgb(138, 92, 246),
                Color32::from_rgb(196, 165, 255),
                Color32::from_rgba_unmultiplied(138, 92, 246, 85),
            ),
            OrbState::Acting => (
                Color32::from_rgb(36, 208, 138),
                Color32::from_rgb(148, 248, 204),
                Color32::from_rgba_unmultiplied(36, 208, 138, 85),
            ),
            OrbState::Confirming => (
                Color32::from_rgb(245, 168, 36),
                Color32::from_rgb(255, 224, 130),
                Color32::from_rgba_unmultiplied(245, 168, 36, 95),
            ),
            OrbState::Error => (
                Color32::from_rgb(235, 72, 86),
                Color32::from_rgb(255, 155, 165),
                Color32::from_rgba_unmultiplied(235, 72, 86, 80),
            ),
        };

        let breath = (t * 2.4).sin() * 2.2;
        let voice_boost = if self.orb_state == OrbState::Listening {
            self.smooth_level * 12.0
        } else if self.is_busy() {
            (t * 5.0).sin().abs() * 5.0
        } else {
            0.0
        };

        let base_r = 30.0 + breath * 0.5 + voice_boost * 0.35;

        // Soft outer luminous halo layers
        painter.circle_filled(
            center,
            base_r + 18.0 + voice_boost,
            Color32::from_rgba_unmultiplied(glow.r(), glow.g(), glow.b(), 24),
        );
        painter.circle_filled(
            center,
            base_r + 10.0 + voice_boost * 0.6,
            Color32::from_rgba_unmultiplied(glow.r(), glow.g(), glow.b(), 48),
        );

        // Voice-reactive ripple rings
        if self.orb_state == OrbState::Listening && self.smooth_level > 0.04 {
            let ring_r = base_r + 6.0 + self.smooth_level * 20.0;
            painter.circle_stroke(
                center,
                ring_r,
                Stroke::new(
                    1.8_f32,
                    Color32::from_rgba_unmultiplied(secondary.r(), secondary.g(), secondary.b(), 155),
                ),
            );
        }

        // Orbiting energy dots when Loading / Thinking / Acting
        if matches!(
            self.orb_state,
            OrbState::LoadingModel | OrbState::Thinking | OrbState::Acting | OrbState::Transcribing
        ) {
            for k in 0..3 {
                let angle = t * 3.2 + (k as f32) * (std::f32::consts::TAU / 3.0);
                let orbit_r = base_r + 9.0;
                let p = Pos2::new(
                    center.x + angle.cos() * orbit_r,
                    center.y + angle.sin() * orbit_r,
                );
                painter.circle_filled(p, 3.2, secondary);
            }
        }

        // Core sphere with Sky-like inner plasma gradient illusion
        painter.circle_filled(center, base_r, primary);
        painter.circle_filled(
            Pos2::new(center.x - base_r * 0.14, center.y - base_r * 0.14),
            base_r * 0.72,
            Color32::from_rgba_unmultiplied(secondary.r(), secondary.g(), secondary.b(), 135),
        );
        // Specular glass highlight
        painter.circle_filled(
            Pos2::new(center.x - base_r * 0.30, center.y - base_r * 0.32),
            base_r * 0.24,
            Color32::from_rgba_unmultiplied(255, 255, 255, 160),
        );
        painter.circle_stroke(
            center,
            base_r,
            Stroke::new(
                1.2_f32,
                Color32::from_rgba_unmultiplied(255, 255, 255, 95),
            ),
        );

        // Floating translucent caption pill below the orb
        let pill_rect = Rect::from_center_size(
            Pos2::new(center.x, rect.bottom() - 14.0),
            Vec2::new(152.0, 22.0),
        );
        painter.rect_filled(
            pill_rect,
            CornerRadius::same(11),
            Color32::from_rgba_unmultiplied(15, 18, 25, 215),
        );
        painter.rect_stroke(
            pill_rect,
            CornerRadius::same(11),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 38)),
            egui::StrokeKind::Inside,
        );
        let caption_text = if self.tts_speaking.load(Ordering::Relaxed) {
            "Falando..."
        } else {
            &self.caption
        };
        painter.text(
            pill_rect.center(),
            egui::Align2::CENTER_CENTER,
            caption_text,
            egui::FontId::proportional(11.5),
            Color32::from_rgb(235, 240, 250),
        );
    }

    fn draw_drawer(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::Frame::NONE
            .fill(Color32::from_rgba_unmultiplied(16, 19, 27, 245))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(56, 64, 82)))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("SKYCRAFT")
                            .strong()
                            .size(12.5)
                            .color(Color32::from_rgb(115, 195, 255)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(RichText::new("Sair").size(11.0).color(Color32::from_rgb(235, 110, 110)))
                            .clicked()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button(RichText::new("Só Bolinha").size(11.0)).clicked() {
                            self.set_menu_open(false, ctx);
                        }
                    });
                });

                ui.add_space(6.0);

                // Provider selector (painted status dots, no broken glyphs)
                ui.horizontal_wrapped(|ui| {
                    for (kind, installed) in self.provider_status {
                        let selected = self.provider == kind;
                        let bg = if selected {
                            Color32::from_rgb(38, 66, 112)
                        } else {
                            Color32::from_rgb(26, 30, 40)
                        };
                        let label = if installed {
                            format!("{} [OK]", kind.label())
                        } else {
                            format!("{} [--]", kind.label())
                        };
                        let btn = egui::Button::new(
                            RichText::new(label).size(11.0).color(if selected {
                                Color32::WHITE
                            } else if installed {
                                Color32::from_rgb(130, 225, 165)
                            } else {
                                Color32::from_rgb(135, 140, 155)
                            }),
                        )
                        .fill(bg)
                        .corner_radius(CornerRadius::same(8));

                        if ui
                            .add(btn)
                            .on_hover_text(kind.install_hint())
                            .clicked()
                        {
                            self.provider = kind;
                            self.push_log(format!("Assinatura ativa: {}", kind.label()));
                        }
                    }
                });

                ui.add_space(6.0);

                // Antigravity subscription verification + Model selector
                if self.provider == ProviderKind::Antigravity {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&self.agy_auth_status)
                                .size(10.0)
                                .color(Color32::from_rgb(135, 220, 175)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(RichText::new("Conectar").size(10.0))
                                .on_hover_text("Abre `agy login` para conectar sua conta Antigravity")
                                .clicked()
                                && let Some(bin) = ProviderKind::Antigravity.detect_binary()
                            {
                                antigravity::launch_login(&bin);
                                self.push_log("Login oficial `agy login` aberto no navegador.");
                            }
                        });
                    });

                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Modelo:")
                                .size(10.5)
                                .color(Color32::from_rgb(165, 175, 195)),
                        );
                        let active_m = antigravity::current_model();
                        for m in AgyModel::ALL {
                            let is_sel = active_m == m;
                            let btn = egui::Button::new(
                                RichText::new(m.label()).size(10.5).color(if is_sel {
                                    Color32::WHITE
                                } else {
                                    Color32::from_rgb(175, 190, 215)
                                }),
                            )
                            .fill(if is_sel {
                                Color32::from_rgb(76, 52, 138)
                            } else {
                                Color32::from_rgb(26, 30, 40)
                            })
                            .corner_radius(CornerRadius::same(7));
                            if ui.add(btn).clicked() {
                                antigravity::set_model(m);
                                self.push_log(format!("Modelo Antigravity: {} (aquecendo...)", m.label()));
                                if let Some(bin) = ProviderKind::Antigravity.detect_binary() {
                                    self.rt.spawn(async move {
                                        antigravity::switch_model_and_prewarm(&bin, m).await;
                                    });
                                }
                            }
                        }
                    });
                    ui.add_space(4.0);
                }

                // Natural Portuguese Neural Voice selector
                ui.horizontal(|ui| {
                    let mut speak_on = self.tts_enabled.load(Ordering::Relaxed);
                    if ui
                        .checkbox(&mut speak_on, RichText::new("Voz:").size(11.0))
                        .changed()
                    {
                        self.tts_enabled.store(speak_on, Ordering::Relaxed);
                    }
                    let active_v = self.speaker.profile();
                    for vp in VoiceProfile::ALL {
                        let is_sel = active_v == vp;
                        let btn = egui::Button::new(
                            RichText::new(vp.label()).size(10.0).color(if is_sel {
                                Color32::WHITE
                            } else {
                                Color32::from_rgb(165, 180, 200)
                            }),
                        )
                        .fill(if is_sel {
                            Color32::from_rgb(30, 95, 130)
                        } else {
                            Color32::from_rgb(24, 28, 38)
                        })
                        .corner_radius(CornerRadius::same(6));
                        if ui.add(btn).clicked() {
                            self.speaker.set_profile(vp);
                            self.push_log(format!("Voz alterada: {}", vp.label()));
                            self.speaker.speak(format!("Olá! Agora estou falando com a voz {}.", vp.label()));
                        }
                    }
                });

                if !self.last_transcript.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("Última fala: \"{}\"", self.last_transcript))
                            .size(11.0)
                            .color(Color32::from_rgb(160, 215, 255)),
                    );
                }

                ui.add_space(4.0);

                egui::Frame::NONE
                    .fill(Color32::from_rgb(11, 13, 18))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .stick_to_bottom(true)
                            .max_height(88.0)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                for line in &self.logs {
                                    ui.label(
                                        RichText::new(line)
                                            .monospace()
                                            .size(10.0)
                                            .color(Color32::from_rgb(195, 204, 220)),
                                    );
                                }
                            });
                    });

                ui.add_space(4.0);
                ui.label(
                    RichText::new("Clique: Pausar/Confirmar  •  Botão direito: Menu  •  Alt+Esc / Esc 2x: Parar")
                        .size(9.5)
                        .color(Color32::from_rgb(125, 132, 148)),
                );
            });
    }
}

impl eframe::App for SkycraftOrbApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Pure transparent window background so ONLY the glowing orb floats on desktop
        [0.0, 0.0, 0.0, 0.0]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.speaker.stop();
        self.agent_acting.store(false, Ordering::SeqCst);
        self.guard.trigger_kill();
        cursor_overlay::hide();
        let tmp = std::env::temp_dir();
        let _ = std::fs::remove_file(tmp.join("skycraft_frame.jpg"));
        let _ = std::fs::remove_file(speaker::temp_mp3_path());
        let _ = std::fs::remove_file(tmp.join("skycraft_tts.mp3"));
        let _ = std::fs::remove_file(tmp.join("skycraft_codex_out.txt"));
        self.rt.block_on(providers::antigravity::shutdown_session());
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events(ctx);
        // Smooth 60 FPS orb animation
        ctx.request_repaint_after(Duration::from_millis(16));

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    self.draw_orb(ui, ctx);
                    if self.menu_open {
                        ui.add_space(4.0);
                        self.draw_drawer(ui, ctx);
                    }
                });
            });
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max).collect::<String>())
    }
}
