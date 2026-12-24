use crate::app_index;
use crate::capture;
use crate::control::{self, DesktopAction};
use crate::cursor_overlay;
use crate::fast_commands;
use crate::providers::{self, ProviderKind, StepContext};
use crate::safety::SafetyGuard;
use crate::ui_tree;
use eframe::egui;
use std::sync::{
    Arc,
    atomic::AtomicBool,
    mpsc::Sender,
};
use std::time::Duration;
use tokio::sync::oneshot;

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

    // 1. Antigravity Full Power Mode (autonomous browser, web search, skills, MCPs, knowledge)
    //    Whenever Antigravity is selected and the user isn't explicitly asking to click/type
    //    inside a local native Windows app, unleash agy's full native toolset!
    if provider == ProviderKind::Antigravity && !needs_local_desktop_control_with_guard(&goal, &guard)
    {
        emit(AgentEvent::Thinking("Antigravity (Web/Skills)...".into()));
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

    // 2.5. Speculative Fast-Path pre-launch for compound commands ("abre o Spotify e toca rock")
    //      Opens/focuses the native app BEFORE Step 1's screenshot, eliminating 1-2 LLM turns.
    let prelaunch_goal = goal.clone();
    let prelaunch_guard = guard.clone();
    if let Ok(Some(prelaunch_msg)) = tokio::task::spawn_blocking(move || {
        fast_commands::try_prelaunch_compound(&prelaunch_goal, &prelaunch_guard)
    })
    .await
    {
        emit(AgentEvent::Log(format!("[Fast-Path] {prelaunch_msg}")));
        history.push(format!("[Fast-Path] {prelaunch_msg}"));
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(450)) => {}
            _ = guard.cancelled() => {
                cursor_overlay::hide();
                emit(AgentEvent::Error("Interrompido.".into()));
                return;
            }
        }
    }

    let mut no_change_streak = 0usize;

    for step in 1..=max_steps {
        if guard.is_killed() {
            cursor_overlay::hide();
            emit(AgentEvent::Error("Interrompido.".into()));
            return;
        }

        emit(AgentEvent::Thinking(format!(
            "Vendo tela ({step}/{max_steps})..."
        )));

        // Fail-closed privacy: NEVER capture a screenshot if UI Automation inspection fails
        let ui_snapshot = match tokio::task::spawn_blocking(|| ui_tree::snapshot_active_ui(45))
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

        let pw_rects = ui_snapshot.password_rects.clone();
        let frame = match tokio::task::spawn_blocking(move || {
            capture::capture_primary_screen(&pw_rects)
        })
        .await
        {
            Ok(Ok(f)) => f,
            Ok(Err(e)) => {
                emit(AgentEvent::Error(format!("Erro captura: {e}")));
                return;
            }
            Err(e) => {
                emit(AgentEvent::Error(format!("Erro interno captura: {e}")));
                return;
            }
        };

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

        let step_ctx = StepContext {
            goal: &goal,
            step_index: step,
            max_steps,
            frame: &frame,
            ui_snapshot: &ui_snapshot,
            history: &history,
            open_windows: &open_windows,
            suggested_apps: &suggested_apps,
        };

        let decision = match providers::request_next_action(provider, &step_ctx, &guard).await {
            Ok(d) => d,
            Err(e) => {
                emit(AgentEvent::Error(format!("Erro IA: {e}")));
                return;
            }
        };

        if guard.is_killed() {
            emit(AgentEvent::Error("Interrompido.".into()));
            return;
        }

        let (thought, actions, ai_needs_confirm, ai_confirm_prompt) = decision.into_action_list();
        emit(AgentEvent::Log(format!("[{step}] {thought}")));

        if actions.is_empty() {
            emit(AgentEvent::Finished(thought));
            return;
        }

        // Check ALL actions in the batch for safety risks; never let AI override SafetyGuard warnings
        let detected_risks: Vec<String> = actions
            .iter()
            .filter_map(|a| guard.detect_risky_action(a))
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

        let mut did_mutate = false;
        let mut pending_done: Option<String> = None;
        let bounds = Some((frame.screen_width, frame.screen_height));

        for action in actions {
            if guard.is_killed() {
                emit(AgentEvent::Error(
                    "Interrompido (mouse/teclado humano ou Kill Switch).".into(),
                ));
                return;
            }

            match &action {
                DesktopAction::Reply { message } => {
                    emit(AgentEvent::Finished(message.clone()));
                    return;
                }
                DesktopAction::Done { message } => {
                    // Defer Done until post-action visual verification if we mutated the screen
                    if did_mutate {
                        pending_done = Some(message.clone());
                        break;
                    } else {
                        emit(AgentEvent::Finished(message.clone()));
                        return;
                    }
                }
                _ => {}
            }

            if action.is_mutating() {
                did_mutate = true;
            }

            emit(AgentEvent::Acting(thought.clone()));

            let action_clone = action.clone();
            let guard_clone = guard.clone();
            let acting_clone = agent_acting.clone();
            let exec_result = tokio::task::spawn_blocking(move || {
                control::execute_action(&action_clone, &guard_clone, bounds, Some(&acting_clone))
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

        // Dense 256x160 post-action visual verification (in-memory only, never overwrites masked JPEG)
        if did_mutate {
            tokio::time::sleep(Duration::from_millis(280)).await;
            let after_luma = tokio::task::spawn_blocking(capture::capture_luma_grid_only)
                .await
                .ok()
                .and_then(|r| r.ok());

            let visual_changed = after_luma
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

/// Returns true when the user explicitly asks to manipulate local native Windows UI
/// (clicking on screen, typing into a local app, scrolling a local window, inspecting screen,
/// or acting inside an installed native Windows app / open window).
/// Everything else (web browsing, shopping, research, coding, files, skills, chat) uses
/// Antigravity's full autonomous browser + skills + knowledge engine directly!
#[cfg_attr(not(test), allow(dead_code))]
fn needs_local_desktop_control(goal: &str) -> bool {
    needs_local_desktop_control_with_guard(goal, &SafetyGuard::default())
}

fn needs_local_desktop_control_with_guard(goal: &str, guard: &SafetyGuard) -> bool {
    let lower = goal.to_lowercase();
    let phrase_triggers = [
        "duplo clique",
        "escreve no",
        "escreva no",
        "na tela",
        "minha tela",
        "nessa janela",
        "essa janela",
        "bloco de notas",
        "rola a tela",
        "desce a tela",
        "sobe a tela",
        "fecha a janela",
        "feche a janela",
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
    }
}
