use crate::app_index;
use crate::browser_cdp;
use crate::capture::{self, ScreenRingBuffer};
use crate::control::{self, CoordMap, DesktopAction};
use crate::cursor_overlay;
use crate::fast_commands;
use crate::providers::{self, ProviderKind, StepContext};
use crate::safety::SafetyGuard;
use crate::screen_overlay;
use crate::som;
use crate::ui_tree;
use crate::win_hooks;
use eframe::egui;
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::AtomicBool,
    mpsc::Sender,
};
use std::time::Duration;
use tokio::sync::oneshot;

/// Thread-safe queue for Mid-Task Steering instructions spoken or typed while the agent is running.
#[derive(Clone, Default)]
pub struct SteeringQueue {
    inner: Arc<Mutex<VecDeque<String>>>,
}

impl SteeringQueue {
    pub fn push(&self, note: String) {
        let trimmed = note.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= 8 {
            q.pop_front();
        }
        q.push_back(trimmed.to_string());
    }

    pub fn drain_all(&self) -> Vec<String> {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    }

    pub fn clear(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// Feature configuration passed to `run_goal`.
#[derive(Clone)]
pub struct AgentOptions {
    pub som_auto_enabled: bool,
    pub streaming_actions: bool,
    pub ring_buffer: Option<Arc<ScreenRingBuffer>>,
    pub steering: SteeringQueue,
}

impl Default for AgentOptions {
    fn default() -> Self {
        Self {
            som_auto_enabled: true,
            streaming_actions: true,
            ring_buffer: None,
            steering: SteeringQueue::default(),
        }
    }
}

#[derive(Debug)]
pub enum AgentEvent {
    VoiceLoading(String),
    VoiceReady,
    VoiceTranscribing,
    VoiceTranscript(String),
    AuthStatus(String),
    Thinking(String),
    Acting(String),
    ConfirmationRequired {
        prompt: String,
        respond_tx: oneshot::Sender<bool>,
    },
    Log(String),
    Finished(String),
    Error(String),
}

#[allow(clippy::too_many_arguments)]
pub async fn run_goal(
    run_id: u64,
    goal: String,
    provider: ProviderKind,
    max_steps: usize,
    conversation_memory: Vec<String>,
    guard: SafetyGuard,
    agent_acting: Arc<AtomicBool>,
    options: AgentOptions,
    tx: Sender<(u64, AgentEvent)>,
    egui_ctx: egui::Context,
) {
    let emit = |ev: AgentEvent| {
        let _ = tx.send((run_id, ev));
        egui_ctx.request_repaint();
    };

    emit(AgentEvent::Log(format!(
        "Voz -> {} | \"{}\"",
        provider.label(),
        goal
    )));

    // 0. Instant local Rust command router (< 5ms, zero AI call)
    if let Some(instant_reply) = fast_commands::try_execute_instant(&goal, &guard) {
        emit(AgentEvent::Log(format!("[Instantâneo] {instant_reply}")));
        emit(AgentEvent::Finished(instant_reply));
        return;
    }

    let mut history: Vec<String> = conversation_memory;

    // 1. Desktop-First routing for Antigravity:
    //    Skycraft is a general computer-use agent (browsers, YouTube videos, LinkedIn posts,
    //    documents, File Explorer, native apps). Only route to `request_antigravity_full`
    //    (headless chat/web research without screen control) for PURE general-knowledge chat
    //    or explicit web-only research that does NOT involve operating the user's screen/apps.
    if provider == ProviderKind::Antigravity && is_pure_chat_or_web_research(&goal, &guard) {
        emit(AgentEvent::Thinking("Antigravity (Chat/Web)...".into()));
        match providers::request_antigravity_full(&goal, &history, &guard).await {
            Ok(answer) => {
                if guard.is_killed() {
                    return;
                }
                let clean = answer.trim();
                let final_msg = if clean.is_empty() {
                    "Pronto, concluí no Antigravity.".to_string()
                } else {
                    clean.to_string()
                };
                emit(AgentEvent::Finished(final_msg));
                return;
            }
            Err(e) => {
                emit(AgentEvent::Error(format!("Erro Antigravity: {e}")));
                return;
            }
        }
    }

    // 2. Fast conversational path for non-Antigravity providers (Claude/Codex/Gemini)
    if is_likely_pure_chat(&goal) {
        emit(AgentEvent::Thinking("Respondendo...".into()));
        match providers::request_fast_chat(provider, &goal, &history, &guard).await {
            Ok(decision) => {
                if guard.is_killed() {
                    return;
                }
                let (_thought, actions, _, _) = decision.into_action_list();
                if let Some(DesktopAction::Reply { message } | DesktopAction::Done { message }) =
                    actions.first()
                {
                    emit(AgentEvent::Finished(message.clone()));
                    return;
                }
            }
            Err(e) => {
                if guard.is_killed() {
                    return;
                }
                emit(AgentEvent::Error(format!("Erro IA: {e}")));
                return;
            }
        }
    }

    // 2.5. Speculative Fast-Path pre-launch for compound commands ("abre o Spotify e toca rock",
    //      "entra no LinkedIn e faz uma publicação"). Opens/focuses the app or site BEFORE Step 1!
    let prelaunch_goal = goal.clone();
    let prelaunch_guard = guard.clone();
    if let Ok(Some((prelaunch_msg, is_web))) = tokio::task::spawn_blocking(move || {
        fast_commands::try_prelaunch_compound(&prelaunch_goal, &prelaunch_guard)
    })
    .await
    {
        emit(AgentEvent::Log(format!("[Fast-Path] {prelaunch_msg}")));
        history.push(format!("[Fast-Path] {prelaunch_msg}"));
        let settle_ms = if is_web { 1500 } else { 550 };
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(settle_ms)) => {}
            _ = guard.cancelled() => {
                cursor_overlay::hide();
                emit(AgentEvent::Error("Interrompido.".into()));
                return;
            }
        }
    }

    let mut no_change_streak = 0usize;
    let mut idle_steering_streak = 0usize;

    for step in 1..=max_steps {
        if guard.is_killed() {
            cursor_overlay::hide();
            emit(AgentEvent::Error("Interrompido.".into()));
            return;
        }

        // Drain any live Mid-Task Steering instructions spoken/typed while previous step ran
        let steering_notes = options.steering.drain_all();
        for note in &steering_notes {
            emit(AgentEvent::Log(format!("[Steering] \"{note}\"")));
            history.push(format!("AJUSTE DO USUÁRIO EM TEMPO REAL: \"{note}\""));
        }

        emit(AgentEvent::Thinking(format!(
            "Vendo tela ({step}/{max_steps})..."
        )));

        // Fail-closed privacy: NEVER capture a screenshot if UI Automation inspection fails
        let ui_snapshot = match tokio::task::spawn_blocking(|| ui_tree::snapshot_active_ui(90))
            .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                emit(AgentEvent::Error(format!(
                    "Privacidade (fail-closed): captura bloqueada porque a inspeção UIA falhou ({e})."
                )));
                return;
            }
            Err(e) => {
                emit(AgentEvent::Error(format!(
                    "Privacidade (fail-closed): erro interno na inspeção UIA ({e})."
                )));
                return;
            }
        };

        if guard.is_sensitive_window(&ui_snapshot.active_window) {
            emit(AgentEvent::Error(format!(
                "Privacidade: janela sensível (\"{}\").",
                ui_snapshot.active_window
            )));
            return;
        }
        if let Some(sens_win) = ui_snapshot
            .visible_windows
            .iter()
            .find(|title| guard.is_sensitive_window(title))
        {
            emit(AgentEvent::Error(format!(
                "Privacidade: janela sensível visível na tela (\"{sens_win}\")."
            )));
            return;
        }

        let fg_proc = win_hooks::foreground_process_name().unwrap_or_default();
        let use_som = options.som_auto_enabled
            && som::is_web_or_electron_window(&ui_snapshot.active_window, &fg_proc);
        let pw_rects = ui_snapshot.password_rects.clone();
        let som_nodes = if use_som {
            Some(ui_snapshot.elements.clone())
        } else {
            None
        };

        // Step 1 zero-latency Ring Buffer hit when a fresh (< 650ms) masked frame matches the active window
        let cached_step1 = if step == 1 && !use_som {
            options.ring_buffer.as_ref().and_then(|rb| {
                rb.materialize_if_fresh(Duration::from_millis(650), &ui_snapshot.active_window)
            })
        } else {
            None
        };

        let (frame, som_result) = if let Some(cached) = cached_step1 {
            emit(AgentEvent::Log(
                "[Ring Buffer] Frame mascarado fresco reutilizado (< 1ms)".into(),
            ));
            (cached, som::SomOverlayResult::default())
        } else {
            match tokio::task::spawn_blocking(move || {
                capture::capture_primary_screen_with_som(&pw_rects, som_nodes.as_deref())
            })
            .await
            {
                Ok(Ok(pair)) => pair,
                Ok(Err(e)) => {
                    emit(AgentEvent::Error(format!("Erro captura: {e}")));
                    return;
                }
                Err(e) => {
                    emit(AgentEvent::Error(format!("Erro interno captura: {e}")));
                    return;
                }
            }
        };

        if !som_result.marks.is_empty() {
            emit(AgentEvent::Log(format!(
                "[Set-of-Marks] {} badges aplicados em \"{}\"",
                som_result.marks.len(),
                ui_snapshot.active_window
            )));
        }

        emit(AgentEvent::Thinking(format!(
            "Pensando ({})...",
            provider.label()
        )));

        let open_windows: Vec<String> = app_index::list_open_windows(&guard)
            .into_iter()
            .take(12)
            .map(|w| {
                if w.process_name.is_empty() {
                    w.title
                } else {
                    format!("{} ({})", w.title, w.process_name)
                }
            })
            .collect();
        let suggested_apps = app_index::suggest_top_apps(&goal, 5);
        let som_table = som_result.prompt_table();
        // Only read Chromium CDP DOM when a Chromium browser is actually foregrounded
        // (prevents background Chrome tabs from leaking into Firefox/Electron prompts)
        // and strictly filter out sensitive banking/vault tabs by both title and URL.
        let cdp_snapshot = if use_som
            && browser_cdp::is_chromium_process(&fg_proc)
            && browser_cdp::is_cdp_available()
        {
            let win_t = ui_snapshot.active_window.clone();
            tokio::task::spawn_blocking(move || browser_cdp::snapshot_active_page_dom(&win_t, 60))
                .await
                .ok()
                .flatten()
                .filter(|c| {
                    !guard.is_sensitive_window(&c.tab_title)
                        && !guard.is_sensitive_window(&c.tab_url)
                })
        } else {
            None
        };
        if let Some(ref cdp) = cdp_snapshot
            && !cdp.elements.is_empty()
        {
            emit(AgentEvent::Log(format!(
                "[CDP DOM] {} elementos lidos em \"{}\"",
                cdp.elements.len(),
                cdp.tab_title
            )));
        }
        let cdp_dom_table = cdp_snapshot
            .as_ref()
            .map(|s| s.prompt_table())
            .unwrap_or_default();
        let ring_summary = options
            .ring_buffer
            .as_ref()
            .and_then(|rb| rb.recent_change_summary());

        let is_complex_task = providers::antigravity::is_complex_desktop_goal(&goal);
        let step_ctx = StepContext {
            goal: &goal,
            step_index: step,
            max_steps,
            frame: &frame,
            ui_snapshot: &ui_snapshot,
            history: &history,
            open_windows: &open_windows,
            suggested_apps: &suggested_apps,
            som_table: &som_table,
            cdp_dom_table: &cdp_dom_table,
            ring_summary: ring_summary.as_deref(),
            steering_notes: &steering_notes,
            no_change_streak,
            is_complex_task,
        };

        let bounds = Some((frame.screen_width, frame.screen_height));
        let mut did_mutate = false;
        let stream_enabled = options.streaming_actions;
        let som_for_stream = som_result.clone();
        let cdp_for_stream = cdp_snapshot.clone();
        let mut streamed_history: Vec<String> = Vec::new();

        let (decision, streamed_count) = match providers::request_next_action_streaming(
            provider,
            &step_ctx,
            &guard,
            |stream_act| {
                if !stream_enabled || guard.is_killed() {
                    return false;
                }
                if detect_action_risk_with_context(
                    &stream_act,
                    &som_for_stream,
                    cdp_for_stream.as_ref(),
                    &guard,
                )
                .is_some()
                {
                    return false;
                }
                let resolved = resolve_som_action(stream_act, &som_for_stream);
                if guard.detect_risky_action(&resolved).is_some() {
                    return false;
                }
                if resolved.is_mutating() {
                    did_mutate = true;
                }
                emit(AgentEvent::Acting("Executando (stream)...".into()));
                match execute_action_with_cdp(
                    &resolved,
                    cdp_for_stream.as_ref(),
                    &guard,
                    bounds,
                    Some(&agent_acting),
                ) {
                    Ok(summary) => {
                        emit(AgentEvent::Log(format!("[{step}][stream] -> {summary}")));
                        streamed_history.push(format!("Passo {step} (stream): {summary}"));
                        true
                    }
                    Err(_) => false,
                }
            },
        )
        .await
        {
            Ok(pair) => pair,
            Err(e) => {
                emit(AgentEvent::Error(format!("Erro IA: {e}")));
                return;
            }
        };

        history.extend(streamed_history);

        if guard.is_killed() {
            emit(AgentEvent::Error("Interrompido.".into()));
            return;
        }

        let coord_space = decision.coord_space;
        let (thought, all_actions, ai_needs_confirm, ai_confirm_prompt) = decision.into_action_list();
        emit(AgentEvent::Log(format!("[{step}] {thought}")));

        if all_actions.is_empty() {
            emit(AgentEvent::Finished(thought));
            return;
        }

        // Skip actions already executed incrementally during streaming; check risk BEFORE resolving SomClick
        let remaining_raw: Vec<DesktopAction> = all_actions
            .into_iter()
            .skip(streamed_count)
            .collect();

        // Check ALL remaining actions in the batch for safety risks; never let AI, SoM, or CDP override SafetyGuard
        let detected_risks: Vec<String> = remaining_raw
            .iter()
            .filter_map(|a| {
                detect_action_risk_with_context(a, &som_result, cdp_snapshot.as_ref(), &guard)
            })
            .collect();

        let actions: Vec<DesktopAction> = remaining_raw
            .into_iter()
            .map(|a| {
                // Remap raw (x, y) coordinates BEFORE resolving SomClick (SoM marks are already in real screen pixels)
                let remapped = a.remap_coords(
                    coord_space,
                    CoordMap {
                        screen_w: frame.screen_width,
                        screen_h: frame.screen_height,
                        image_w: frame.image_width,
                        image_h: frame.image_height,
                        monitor_x: frame.monitor_x,
                        monitor_y: frame.monitor_y,
                    },
                );
                resolve_som_action(remapped, &som_result)
            })
            .collect();

        if ai_needs_confirm || !detected_risks.is_empty() {
            let prompt_msg = if !detected_risks.is_empty() {
                let risk_summary = detected_risks.join("; ");
                match ai_confirm_prompt {
                    Some(ai_msg) if !ai_msg.trim().is_empty() => {
                        format!("{risk_summary} ({ai_msg})")
                    }
                    _ => risk_summary,
                }
            } else {
                ai_confirm_prompt.unwrap_or_else(|| thought.clone())
            };

            let (resp_tx, resp_rx) = oneshot::channel::<bool>();
            emit(AgentEvent::ConfirmationRequired {
                prompt: prompt_msg.clone(),
                respond_tx: resp_tx,
            });

            match resp_rx.await {
                Ok(true) => {
                    emit(AgentEvent::Log(format!("Confirmado: {prompt_msg}")));
                }
                _ => {
                    emit(AgentEvent::Error(
                        "Ação crítica cancelada pelo usuário.".into(),
                    ));
                    return;
                }
            }
        }

        let mut pending_done: Option<String> = None;
        let mut last_wait_ms: u64 = 0;
        let mut replanned_by_steering = false;

        for action in actions {
            if guard.is_killed() {
                screen_overlay::clear();
                emit(AgentEvent::Error(
                    "Interrompido (mouse/teclado humano ou Kill Switch).".into(),
                ));
                return;
            }

            // NEVER let stray background-audio steering override a terminal `Reply` or a
            // non-mutating `Done` (prevents 10-step infinite loops when TV/room audio leaks in).
            if !should_interrupt_action_for_steering(&action, did_mutate) {
                match &action {
                    DesktopAction::Reply { message } | DesktopAction::Done { message } => {
                        options.steering.clear();
                        emit(AgentEvent::Finished(message.clone()));
                        return;
                    }
                    _ => {}
                }
            }

            // If user sent a Mid-Task Steering note mid-batch, pause batch and replan (bounded cap)
            if idle_steering_streak < 2 {
                let live_steering = options.steering.drain_all();
                if !live_steering.is_empty() {
                    for note in live_steering {
                        emit(AgentEvent::Log(format!("[Steering ao vivo] \"{note}\"")));
                        history.push(format!("AJUSTE DO USUÁRIO EM TEMPO REAL: \"{note}\""));
                    }
                    pending_done = None;
                    replanned_by_steering = true;
                    break;
                }
            }

            match &action {
                DesktopAction::Reply { message } => {
                    options.steering.clear();
                    emit(AgentEvent::Finished(message.clone()));
                    return;
                }
                DesktopAction::Done { message } => {
                    // Defer Done until post-action visual verification if we mutated the screen
                    if did_mutate {
                        pending_done = Some(message.clone());
                        break;
                    } else {
                        options.steering.clear();
                        emit(AgentEvent::Finished(message.clone()));
                        return;
                    }
                }
                _ => {}
            }

            if action.is_mutating() {
                did_mutate = true;
                last_wait_ms = 0;
            } else if let DesktopAction::Wait { ms } = action {
                last_wait_ms = ms;
            }

            emit(AgentEvent::Acting(thought.clone()));

            let action_clone = action.clone();
            let guard_clone = guard.clone();
            let acting_clone = agent_acting.clone();
            let cdp_clone = cdp_snapshot.clone();
            let exec_result = tokio::task::spawn_blocking(move || {
                execute_action_with_cdp(
                    &action_clone,
                    cdp_clone.as_ref(),
                    &guard_clone,
                    bounds,
                    Some(&acting_clone),
                )
            })
            .await;

            match exec_result {
                Ok(Ok(summary)) => {
                    emit(AgentEvent::Log(format!("[{step}] -> {summary}")));
                    history.push(format!("Passo {step}: {summary}"));
                }
                Ok(Err(e)) => {
                    emit(AgentEvent::Error(format!("Falha na ação: {e}")));
                    return;
                }
                Err(e) => {
                    emit(AgentEvent::Error(format!("Erro thread controle: {e}")));
                    return;
                }
            }

            tokio::time::sleep(Duration::from_millis(120)).await;
        }

        if guard.is_killed() {
            emit(AgentEvent::Error(
                "Interrompido (mouse/teclado humano ou Kill Switch).".into(),
            ));
            return;
        }

        if did_mutate {
            idle_steering_streak = 0;
        } else if replanned_by_steering {
            idle_steering_streak += 1;
        }

        // Dense 256x160 post-action visual + foreground-title verification (in-memory only)
        if did_mutate {
            let settle_ms = if last_wait_ms >= 500 { 120 } else { 260 };
            tokio::time::sleep(Duration::from_millis(settle_ms)).await;
            let after_luma = tokio::task::spawn_blocking(capture::capture_luma_grid_only)
                .await
                .ok()
                .and_then(|r| r.ok());

            let title_changed = win_hooks::foreground_window_title()
                .is_some_and(|t| !t.eq_ignore_ascii_case("skycraft") && t != ui_snapshot.active_window);

            let visual_changed = title_changed
                || after_luma
                    .as_ref()
                    .map(|grid| capture::frame_changed(&frame.luma_grid, grid))
                    .unwrap_or(true);

            if !visual_changed {
                no_change_streak += 1;
                emit(AgentEvent::Log(format!(
                    "[Verificação 256x160] Nenhuma mudança visual detectada ({no_change_streak}/3)."
                )));
                if no_change_streak >= 3 {
                    emit(AgentEvent::Error(
                        "Loop travado: a tela não respondeu após 3 tentativas.".into(),
                    ));
                    return;
                }
                history.push(
                    "AVISO VISUAL: A tela NÃO mudou após a última ação. Não diga 'done' ainda; tente clicar diretamente no elemento alvo ou usar ui_click.".into(),
                );
                // Reject premature `Done` and continue loop so AI can recover!
                continue;
            } else {
                no_change_streak = 0;
                if let Some(done_msg) = pending_done {
                    emit(AgentEvent::Finished(done_msg));
                    return;
                }
            }
        } else if let Some(done_msg) = pending_done {
            emit(AgentEvent::Finished(done_msg));
            return;
        }
    }

    emit(AgentEvent::Finished(format!(
        "Concluído ({max_steps} passos)."
    )));
}

fn execute_action_with_cdp(
    action: &DesktopAction,
    cdp_snapshot: Option<&browser_cdp::CdpPageSnapshot>,
    guard: &SafetyGuard,
    bounds: Option<(u32, u32)>,
    agent_acting: Option<&AtomicBool>,
) -> anyhow::Result<String> {
    if guard.is_killed() {
        cursor_overlay::hide();
        return Err(anyhow::anyhow!("Execução interrompida pelo Kill Switch"));
    }
    match action {
        DesktopAction::BrowserClick { id } => {
            let snap = cdp_snapshot.ok_or_else(|| {
                anyhow::anyhow!("Sessão CDP indisponível para BrowserClick [{id}]")
            })?;
            browser_cdp::click_element(&snap.ws_url, *id)
        }
        DesktopAction::BrowserType {
            id,
            text,
            press_enter,
        } => {
            let snap = cdp_snapshot.ok_or_else(|| {
                anyhow::anyhow!("Sessão CDP indisponível para BrowserType [{id}]")
            })?;
            browser_cdp::type_into_element(&snap.ws_url, *id, text, press_enter.unwrap_or(false))
        }
        DesktopAction::BrowserNavigate { url } => {
            if let Some(snap) = cdp_snapshot {
                browser_cdp::navigate_active_tab(&snap.ws_url, url)
            } else {
                control::execute_action(
                    &DesktopAction::OpenUrl { url: url.clone() },
                    guard,
                    bounds,
                    agent_acting,
                )
            }
        }
        _ => control::execute_action(action, guard, bounds, agent_acting),
    }
}

fn detect_action_risk_with_context(
    action: &DesktopAction,
    som_res: &som::SomOverlayResult,
    cdp_res: Option<&browser_cdp::CdpPageSnapshot>,
    guard: &SafetyGuard,
) -> Option<String> {
    if let DesktopAction::BrowserClick { id } = action
        && let Some(el) = cdp_res.and_then(|s| s.resolve(*id))
    {
        return guard.detect_risky_action(&DesktopAction::UiClick {
            name: el.label.clone(),
        });
    }
    detect_action_risk_with_som(action, som_res, guard)
}

fn detect_action_risk_with_som(
    action: &DesktopAction,
    som_res: &som::SomOverlayResult,
    guard: &SafetyGuard,
) -> Option<String> {
    if let DesktopAction::SomClick { id } = action
        && let Some(mark) = som_res.resolve(*id)
    {
        return guard.detect_risky_action(&DesktopAction::UiClick {
            name: mark.name.clone(),
        });
    }
    guard.detect_risky_action(action)
}

fn resolve_som_action(action: DesktopAction, som_res: &som::SomOverlayResult) -> DesktopAction {
    if let DesktopAction::SomClick { id } = action
        && let Some(mark) = som_res.resolve(id)
    {
        return DesktopAction::Click {
            x: mark.x,
            y: mark.y,
        };
    }
    action
}

/// Returns `false` for terminal non-mutating responses (`Reply`, or `Done` when the screen was
/// not mutated) so stray background-audio steering cannot trap the agent in an endless replan loop.
fn should_interrupt_action_for_steering(action: &DesktopAction, did_mutate: bool) -> bool {
    match action {
        DesktopAction::Reply { .. } => false,
        DesktopAction::Done { .. } => did_mutate,
        _ => true,
    }
}

/// Returns true when a voice transcript during Headset Barge-in is an explicit stop/abort command.
pub fn is_barge_in_stop_word(transcript: &str) -> bool {
    let lower = transcript
        .trim()
        .to_lowercase()
        .trim_matches(|c: char| !c.is_alphanumeric() && !c.is_whitespace())
        .to_string();
    matches!(
        lower.as_str(),
        "para"
            | "pare"
            | "parar"
            | "cancela"
            | "cancelar"
            | "chega"
            | "silencio"
            | "silêncio"
            | "stop"
            | "aborta"
            | "abortar"
    )
}

/// Desktop-first classifier: returns `true` ONLY when the user's request is pure spoken Q&A,
/// casual conversation, or explicit headless web research that does NOT involve operating
/// the user's visible screen, browser tabs, YouTube videos, LinkedIn, documents, files, or apps.
#[cfg_attr(not(test), allow(dead_code))]
fn is_pure_chat_or_web_research(goal: &str, guard: &SafetyGuard) -> bool {
    let lower = goal.to_lowercase();
    let norm = app_index::normalize_pt(goal);

    // Explicit Antigravity headless/browser-subagent invocation
    if norm.contains("no browser do antigravity") || norm.contains("no antigravity") {
        return true;
    }

    // Any desktop/browser/document/app/screen action verb or object MUST use live visual desktop control!
    if needs_local_desktop_control_with_guard(goal, guard) {
        return false;
    }

    let desktop_action_words = [
        "abre",
        "abra",
        "abrir",
        "fecha",
        "feche",
        "fechar",
        "entra",
        "entre",
        "entrar",
        "acessa",
        "acesse",
        "acessar",
        "posta",
        "poste",
        "postar",
        "publica",
        "publique",
        "publicar",
        "publicacao",
        "postagem",
        "escreve",
        "escreva",
        "escrever",
        "redige",
        "redija",
        "preenche",
        "preencha",
        "preencher",
        "edita",
        "edite",
        "editar",
        "cria",
        "crie",
        "criar",
        "envia",
        "envie",
        "enviar",
        "manda",
        "mande",
        "mandar",
        "responde",
        "responda",
        "responder",
        "comenta",
        "comente",
        "comentar",
        "curte",
        "curtir",
        "inscreve",
        "toca",
        "toque",
        "reproduz",
        "reproduza",
        "assiste",
        "assistir",
        "baixa",
        "baixe",
        "baixar",
        "salva",
        "salve",
        "salvar",
        "apaga",
        "apague",
        "exclui",
        "deleta",
        "renomeia",
        "move",
        "mover",
        "muda",
        "mude",
        "troca",
        "troque",
        "volta",
        "avanca",
        "atualiza",
        "recarrega",
        "video",
        "videos",
        "documento",
        "documentos",
        "arquivo",
        "arquivos",
        "pasta",
        "pastas",
        "navegador",
        "aba",
        "guia",
        "pagina",
        "linkedin",
        "youtube",
        "whatsapp",
        "gmail",
        "outlook",
        "instagram",
        "facebook",
        "twitter",
        "firefox",
        "chrome",
        "edge",
        "planilha",
        "formulario",
        "desktop",
        "tela",
        "janela",
        "botao",
        "link",
        "menu",
    ];
    if norm
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| desktop_action_words.contains(&w))
    {
        return false;
    }

    // Pure Q&A, greetings, explanations, or spoken web lookups ("o que é docker", "pesquisa receita de bolo")
    let pure_chat_or_lookup_cues = [
        "o que e ",
        "quem e ",
        "quem foi ",
        "qual e ",
        "qual a ",
        "quais sao ",
        "quanto e ",
        "quanto esta ",
        "quanto custa ",
        "como fazer ",
        "como funciona ",
        "como trocar ",
        "por que ",
        "porque ",
        "me explica",
        "explique",
        "me conta",
        "me fale sobre",
        "me diz",
        "diga ",
        "resuma sobre",
        "pesquisa ",
        "pesquise ",
        "busca ",
        "busque ",
        "previsao do tempo",
        "cotacao ",
        "traduz ",
        "traduza ",
        "ola",
        "oi",
        "bom dia",
        "boa tarde",
        "boa noite",
        "tudo bem",
        "obrigado",
        "obrigada",
        "valeu",
    ];
    if pure_chat_or_lookup_cues
        .iter()
        .any(|cue| norm.starts_with(cue) || norm == cue.trim() || lower.contains(cue))
    {
        return true;
    }

    // Default to visual desktop control whenever intent is ambiguous so the user is never stuck headless!
    false
}

/// Returns true when the user explicitly asks to manipulate local native Windows UI
/// (clicking on screen, typing into a local app, scrolling a local window, inspecting screen,
/// guiding visually with annotations, or acting inside an installed native Windows app / open window).
#[cfg_attr(not(test), allow(dead_code))]
fn needs_local_desktop_control(goal: &str) -> bool {
    !is_pure_chat_or_web_research(goal, &SafetyGuard::default())
}

fn needs_local_desktop_control_with_guard(goal: &str, guard: &SafetyGuard) -> bool {
    let lower = goal.to_lowercase();
    let phrase_triggers = [
        "duplo clique",
        "escreve no",
        "escreva no",
        "na tela",
        "minha tela",
        "essa tela",
        "nesta tela",
        "nessa janela",
        "essa janela",
        "bloco de notas",
        "rola a tela",
        "rola pra",
        "rola para",
        "desce a tela",
        "sobe a tela",
        "fecha a janela",
        "feche a janela",
        "fecha isso",
        "feche isso",
        "fecha essa",
        "feche essa",
        "me mostra",
        "me mostre",
        "me guia",
        "me guie",
        "destaca onde",
        "circula onde",
        "aponta onde",
        "limpa as anotações",
        "limpa as anotacoes",
        "o que está escrito",
        "o que esta escrito",
        "o que tá escrito",
        "o que ta escrito",
        "o que tem aberto",
        "o que está aberto",
        "o que esta aberto",
        "lê isso",
        "leia isso",
        "lê aqui",
        "leia aqui",
        "lê a tela",
        "leia a tela",
        "olha aqui",
        "olha isso",
        "olhe aqui",
        "vê aqui",
        "veja aqui",
        "traduz isso",
        "traduz essa",
        "resume isso",
        "resuma isso",
        "modo escuro",
        "modo claro",
        "muda o tema",
        "mude o tema",
        "responde essa",
        "responda essa",
        "responde a mensagem",
        "responda a mensagem",
        "preenche esse",
        "preencha esse",
        "envia isso",
        "envie isso",
        "salva isso",
        "salve isso",
        "dá play",
        "da play",
        "pausa o",
        "pause o",
        "aumenta a fonte",
        "diminui a fonte",
        "dá zoom",
        "da zoom",
        "ativa o",
        "ative o",
        "ativa a",
        "ative a",
        "desativa o",
        "desative o",
        "desativa a",
        "desative a",
        "marca essa",
        "marque essa",
        "desmarca essa",
        "desmarque essa",
    ];
    if phrase_triggers.iter().any(|p| lower.contains(p)) {
        return true;
    }

    let word_triggers = [
        "clica",
        "clique",
        "clicar",
        "digita",
        "digite",
        "aperta",
        "aperte",
        "pressiona",
        "pressione",
        "seleciona",
        "selecione",
        "arrasta",
        "arraste",
        "notepad",
        "excel",
        "word",
        "powerpoint",
        "spotify",
        "calculadora",
        "minimiza",
        "maximiza",
        "copia",
        "cola",
    ];
    if lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| word_triggers.contains(&w))
    {
        return true;
    }

    app_index::mentions_local_app_with_intent(goal, guard)
}

fn is_likely_pure_chat(goal: &str) -> bool {
    let lower = goal.to_lowercase();
    let action_verbs = [
        "abre",
        "abra",
        "abrir",
        "fecha",
        "feche",
        "fechar",
        "clica",
        "clique",
        "clicar",
        "digita",
        "digite",
        "escreva",
        "escreve",
        "pesquisa",
        "pesquise",
        "busca",
        "busque",
        "mostra",
        "mostre",
        "olha",
        "olhe",
        "veja",
        "tela",
        "janela",
        "arquivo",
        "pasta",
        "navegador",
        "chrome",
        "edge",
        "bloco",
        "notepad",
        "whatsapp",
        "youtube",
        "spotify",
        "manda",
        "envia",
        "envie",
        "apaga",
        "delete",
        "exclui",
        "rola",
        "desce",
        "sobe",
        "minimiza",
        "maximiza",
        "copia",
        "cola",
    ];
    !action_verbs.iter().any(|v| lower.contains(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_local_desktop_control_avoids_substring_false_positives() {
        assert!(!needs_local_desktop_control("pesquisa receita de bolo de chocolate"));
        assert!(!needs_local_desktop_control("como trocar minha password no site"));
        assert!(!needs_local_desktop_control("busca passagens para o Rio"));
        assert!(!needs_local_desktop_control("o que é docker"));
        assert!(needs_local_desktop_control("abre o excel e soma a coluna"));
        assert!(needs_local_desktop_control("abre o terminal e lista a pasta"));
        assert!(needs_local_desktop_control("clica no botão enviar na tela"));
        assert!(needs_local_desktop_control("cola o texto aqui"));
        assert!(needs_local_desktop_control("me mostra onde fica o botão salvar"));
        assert!(needs_local_desktop_control("me guia nessa tela"));
        assert!(needs_local_desktop_control("ativa o modo escuro"));
        assert!(needs_local_desktop_control("lê o que tá escrito aqui"));
        assert!(needs_local_desktop_control("responde essa mensagem"));
        assert!(needs_local_desktop_control("preenche esse formulário"));
        assert!(needs_local_desktop_control("aperta enter"));
        assert!(needs_local_desktop_control("abre o vídeo"));
        assert!(needs_local_desktop_control("abre os vídeos"));
        assert!(needs_local_desktop_control("entra no LinkedIn e faz uma publicação"));
        assert!(needs_local_desktop_control("preenche esse documento pra mim"));
        assert!(needs_local_desktop_control("abre o gerenciador de arquivos"));
    }

    #[test]
    fn steering_queue_and_barge_in_stop_words_work() {
        let q = SteeringQueue::default();
        q.push("não, clica no segundo botão".into());
        q.push("   ".into());
        assert_eq!(q.drain_all(), vec!["não, clica no segundo botão"]);
        assert!(q.drain_all().is_empty());

        assert!(is_barge_in_stop_word("Para!"));
        assert!(is_barge_in_stop_word("cancela"));
        assert!(!is_barge_in_stop_word("para o botão azul"));

        // Terminal Reply or non-mutating Done MUST NOT be overridden by ambient steering noise
        assert!(!should_interrupt_action_for_steering(
            &DesktopAction::Reply {
                message: "Não entendi.".into()
            },
            false
        ));
        assert!(!should_interrupt_action_for_steering(
            &DesktopAction::Done {
                message: "Encerrando.".into()
            },
            false
        ));
        // Mutating Done and active actions CAN still be steered mid-task
        assert!(should_interrupt_action_for_steering(
            &DesktopAction::Done {
                message: "Cliquei.".into()
            },
            true
        ));
        assert!(should_interrupt_action_for_steering(
            &DesktopAction::Click { x: 100, y: 200 },
            false
        ));
    }

    #[test]
    fn som_click_targeting_destructive_button_triggers_safety_guard() {
        let guard = SafetyGuard::default();
        let som_res = som::SomOverlayResult {
            marks: vec![
                som::SomMark {
                    id: 1,
                    x: 100,
                    y: 100,
                    name: "Excluir arquivo".into(),
                    control_type: "Button".into(),
                },
                som::SomMark {
                    id: 2,
                    x: 200,
                    y: 100,
                    name: "Abrir pasta".into(),
                    control_type: "Button".into(),
                },
            ],
        };
        assert!(
            detect_action_risk_with_som(&DesktopAction::SomClick { id: 1 }, &som_res, &guard)
                .is_some()
        );
        assert!(
            detect_action_risk_with_som(&DesktopAction::SomClick { id: 2 }, &som_res, &guard)
                .is_none()
        );
    }
}
