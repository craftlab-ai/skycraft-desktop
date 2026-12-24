use crate::providers::{build_hidden_command, build_hidden_std_command, kill_process_tree};
use crate::safety::SafetyGuard;
use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;
use tokio::time::{Duration, timeout};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyModel {
    HydrogenLow,
    HydrogenMedium,
    NeonMedium,
}

impl AgyModel {
    pub const ALL: [AgyModel; 3] = [
        AgyModel::HydrogenLow,
        AgyModel::HydrogenMedium,
        AgyModel::NeonMedium,
    ];

    pub fn id(self) -> &'static str {
        match self {
            AgyModel::HydrogenLow => "gemini-4-hydrogen-low",
            AgyModel::HydrogenMedium => "gemini-4-hydrogen-medium",
            AgyModel::NeonMedium => "gemini-4-neon-medium",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AgyModel::HydrogenLow => "Hydrogen Low",
            AgyModel::HydrogenMedium => "Hydrogen Med",
            AgyModel::NeonMedium => "Neon Med",
        }
    }
}

struct PersistentAgy {
    model: AgyModel,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

enum AgyTurnError {
    Cancelled,
    /// Warm session pipe/process died before producing a result -> safe to respawn once.
    DeadTransport(anyhow::Error),
    /// Explicit Antigravity error or turn timeout -> NEVER silently retry side-effecting turns.
    Fatal(anyhow::Error),
}

static AGY_SESSION: OnceLock<Mutex<Option<PersistentAgy>>> = OnceLock::new();
static ACTIVE_MODEL: OnceLock<std::sync::Mutex<AgyModel>> = OnceLock::new();
static DUAL_ROUTING: AtomicBool = AtomicBool::new(true);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

pub fn current_model() -> AgyModel {
    *ACTIVE_MODEL
        .get_or_init(|| std::sync::Mutex::new(AgyModel::HydrogenLow))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub fn set_model(model: AgyModel) {
    if let Ok(mut m) = ACTIVE_MODEL
        .get_or_init(|| std::sync::Mutex::new(AgyModel::HydrogenLow))
        .lock()
    {
        *m = model;
    }
}

pub fn dual_routing_enabled() -> bool {
    DUAL_ROUTING.load(Ordering::Relaxed)
}

pub fn set_dual_routing_enabled(enabled: bool) {
    DUAL_ROUTING.store(enabled, Ordering::Relaxed);
}

/// Dual-Model Routing (Fast Model + Planner):
/// - Conversational / non-vision turns stay on the ultra-fast model (`HydrogenLow`).
/// - Vision desktop tasks escalate to `HydrogenMedium` (Planner), and further escalate to
///   `NeonMedium` when recovering from `no_change_streak >= 1` or deep multi-step loops (`step >= 4`).
/// - When Dual Routing is disabled, always honors the user's manually selected `current_model()`.
pub fn select_model_for_turn(
    dual_enabled: bool,
    manual_model: AgyModel,
    needs_vision: bool,
    step_index: usize,
    no_change_streak: usize,
) -> AgyModel {
    if !dual_enabled {
        return manual_model;
    }
    if !needs_vision {
        return AgyModel::HydrogenLow;
    }
    if no_change_streak >= 1 || step_index >= 4 {
        AgyModel::NeonMedium
    } else {
        match manual_model {
            AgyModel::NeonMedium => AgyModel::NeonMedium,
            _ => AgyModel::HydrogenMedium,
        }
    }
}

async fn terminate_session(mut session: PersistentAgy) {
    let pid = session.child.id();
    let _ = session.child.kill().await;
    kill_process_tree(pid);
}

impl PersistentAgy {
    /// Spawns `agy.exe` in persistent `stream-json` mode with full access to Antigravity's
    /// autonomous browser (`browser_subagent`), web search, skills, MCPs, and workspace knowledge.
    async fn spawn(binary: &Path, model: AgyModel, guard: Option<&SafetyGuard>) -> Result<Self> {
        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            return Err(anyhow!("Aplicativo em encerramento"));
        }
        if let Some(g) = guard
            && g.is_killed()
        {
            return Err(anyhow!("Interrompido pelo usuário"));
        }

        let args = vec![
            "--model".to_string(),
            model.id().to_string(),
            "--input-format".to_string(),
            "stream-json".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--dangerously-skip-permissions".to_string(),
        ];

        let mut cmd = build_hidden_command(binary, &args);
        cmd.kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd
            .spawn()
            .context("Falha ao iniciar sessão persistente do Antigravity CLI (agy)")?;
        let pid = child.id();

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("Falha ao capturar stdin do agy"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("Falha ao capturar stdout do agy"))?;

        let mut reader = BufReader::new(stdout);
        let mut init_line = String::new();

        let init_res = if let Some(g) = guard {
            tokio::select! {
                res = timeout(Duration::from_secs(20), reader.read_line(&mut init_line)) => Some(res),
                _ = g.cancelled() => None,
            }
        } else {
            Some(timeout(Duration::from_secs(20), reader.read_line(&mut init_line)).await)
        };

        match init_res {
            None => {
                let _ = child.kill().await;
                kill_process_tree(pid);
                return Err(anyhow!("Interrompido pelo usuário"));
            }
            Some(Ok(Ok(0))) => {
                let _ = child.kill().await;
                kill_process_tree(pid);
                return Err(anyhow!(
                    "Sessão agy encerrou imediatamente na inicialização (verifique `agy login`)"
                ));
            }
            Some(Ok(Err(e))) => {
                let _ = child.kill().await;
                kill_process_tree(pid);
                return Err(anyhow!("Erro lendo inicialização do agy: {e}"));
            }
            Some(Ok(Ok(_))) | Some(Err(_)) => {}
        }

        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            let _ = child.kill().await;
            kill_process_tree(pid);
            return Err(anyhow!("Aplicativo em encerramento"));
        }

        Ok(Self {
            model,
            child,
            stdin,
            stdout: reader,
        })
    }

    async fn send_turn_streaming<F>(
        &mut self,
        prompt: &str,
        guard: &SafetyGuard,
        turn_timeout_secs: u64,
        mut on_delta: F,
    ) -> std::result::Result<String, AgyTurnError>
    where
        F: FnMut(&str),
    {
        if guard.is_killed() {
            return Err(AgyTurnError::Cancelled);
        }

        let payload = serde_json::json!({
            "event": "user",
            "message": {
                "role": "user",
                "content": prompt
            }
        });
        let mut line = serde_json::to_string(&payload)
            .map_err(|e| AgyTurnError::Fatal(anyhow!("Falha ao serializar JSON do agy: {e}")))?;
        line.push('\n');

        let write_fut = async {
            self.stdin
                .write_all(line.as_bytes())
                .await
                .context("Falha ao enviar turno para sessão agy")?;
            self.stdin
                .flush()
                .await
                .context("Falha ao dar flush no stdin do agy")
        };

        tokio::select! {
            res = timeout(Duration::from_secs(10), write_fut) => {
                match res {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return Err(AgyTurnError::DeadTransport(e)),
                    Err(_) => return Err(AgyTurnError::DeadTransport(anyhow!("Timeout ao escrever no stdin do agy"))),
                }
            }
            _ = guard.cancelled() => return Err(AgyTurnError::Cancelled),
        }

        let mut response_text = String::new();
        let mut buf = String::new();

        let read_fut = async {
            loop {
                buf.clear();
                let n = self
                    .stdout
                    .read_line(&mut buf)
                    .await
                    .map_err(|e| AgyTurnError::DeadTransport(anyhow!("Erro lendo stdout do agy: {e}")))?;
                if n == 0 {
                    return Err(AgyTurnError::DeadTransport(anyhow!(
                        "Sessão agy encerrou inesperadamente"
                    )));
                }
                let trimmed = buf.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let ev = val.get("event").and_then(|v| v.as_str()).unwrap_or("");
                if ev == "result" {
                    let res = val.get("result");
                    let status = res
                        .and_then(|r| r.get("status"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("");
                    if status == "ERROR" {
                        let err = res
                            .and_then(|r| r.get("error"))
                            .and_then(|e| e.as_str())
                            .unwrap_or("Erro desconhecido no agy");
                        return Err(AgyTurnError::Fatal(anyhow!("Antigravity erro: {err}")));
                    }
                    if let Some(resp) = res.and_then(|r| r.get("response")).and_then(|s| s.as_str())
                    {
                        if response_text.is_empty() {
                            on_delta(resp);
                        }
                        response_text = resp.to_string();
                    }
                    return Ok(response_text);
                } else if let Some(chunk) = extract_stream_delta(&val) {
                    response_text.push_str(chunk);
                    on_delta(chunk);
                }
            }
        };

        tokio::select! {
            res = timeout(Duration::from_secs(turn_timeout_secs), read_fut) => {
                match res {
                    Ok(inner) => inner,
                    Err(_) => Err(AgyTurnError::Fatal(anyhow!(
                        "Timeout ({turn_timeout_secs}s) aguardando resposta do Antigravity"
                    ))),
                }
            }
            _ = guard.cancelled() => Err(AgyTurnError::Cancelled),
        }
    }
}

fn extract_stream_delta(val: &Value) -> Option<&str> {
    if let Some(s) = val.get("delta").and_then(|d| d.as_str()) {
        return Some(s);
    }
    if let Some(s) = val
        .get("delta")
        .and_then(|d| d.get("text"))
        .and_then(|t| t.as_str())
    {
        return Some(s);
    }
    if let Some(s) = val
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
    {
        return Some(s);
    }
    None
}

async fn store_or_kill_session(lock: &Mutex<Option<PersistentAgy>>, session: PersistentAgy) {
    let mut session_guard = lock.lock().await;
    if !SHUTTING_DOWN.load(Ordering::SeqCst) && session_guard.is_none() {
        *session_guard = Some(session);
    } else {
        drop(session_guard);
        terminate_session(session).await;
    }
}

/// Calls the persistent warm `agy.exe` session with optional dual-model override and live delta callback.
pub async fn invoke_with_model_and_stream<F>(
    binary: &Path,
    prompt: &str,
    model_override: Option<AgyModel>,
    guard: &SafetyGuard,
    turn_timeout_secs: u64,
    mut on_delta: F,
) -> Result<String>
where
    F: FnMut(&str),
{
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return Err(anyhow!("Aplicativo em encerramento"));
    }
    let desired_model = model_override.unwrap_or_else(current_model);
    let lock = AGY_SESSION.get_or_init(|| Mutex::new(None));

    // Take existing session out of Mutex so we NEVER hold the lock during `spawn()`
    let existing = {
        let mut session_guard = tokio::select! {
            g = lock.lock() => g,
            _ = guard.cancelled() => return Err(anyhow!("Interrompido pelo usuário")),
        };
        if guard.is_killed() {
            return Err(anyhow!("Interrompido pelo usuário"));
        }
        session_guard.take()
    };

    let reused_warm = matches!(&existing, Some(s) if s.model == desired_model);
    let mut session = match existing {
        Some(s) if s.model == desired_model => s,
        Some(old) => {
            terminate_session(old).await;
            PersistentAgy::spawn(binary, desired_model, Some(guard)).await?
        }
        None => PersistentAgy::spawn(binary, desired_model, Some(guard)).await?,
    };

    if guard.is_killed() {
        terminate_session(session).await;
        return Err(anyhow!("Interrompido pelo usuário"));
    }

    match session
        .send_turn_streaming(prompt, guard, turn_timeout_secs, &mut on_delta)
        .await
    {
        Ok(resp) => {
            store_or_kill_session(lock, session).await;
            Ok(resp)
        }
        Err(AgyTurnError::Cancelled) => {
            terminate_session(session).await;
            Err(anyhow!("Interrompido pelo usuário"))
        }
        Err(AgyTurnError::Fatal(e)) => {
            terminate_session(session).await;
            Err(e)
        }
        Err(AgyTurnError::DeadTransport(e)) => {
            terminate_session(session).await;
            // Only retry once when an older warm session died mid-pipe; never double-run fresh failures
            if !reused_warm || guard.is_killed() {
                return Err(e);
            }
            let mut fresh = PersistentAgy::spawn(binary, desired_model, Some(guard)).await?;
            match fresh
                .send_turn_streaming(prompt, guard, turn_timeout_secs, &mut on_delta)
                .await
            {
                Ok(text) => {
                    store_or_kill_session(lock, fresh).await;
                    Ok(text)
                }
                Err(AgyTurnError::Cancelled) => {
                    terminate_session(fresh).await;
                    Err(anyhow!("Interrompido pelo usuário"))
                }
                Err(AgyTurnError::DeadTransport(err) | AgyTurnError::Fatal(err)) => {
                    terminate_session(fresh).await;
                    Err(err)
                }
            }
        }
    }
}

/// Checks real Antigravity subscription login & quota status via `agy usage`.
pub async fn check_auth_status(binary: &Path) -> String {
    let args = vec!["usage".to_string()];
    let mut cmd = build_hidden_command(binary, &args);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match timeout(Duration::from_secs(12), cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            parse_agy_usage_summary(&text)
        }
        Ok(Ok(_)) => "Não autenticado — clique em Conectar Antigravity".to_string(),
        _ => "Não foi possível verificar `agy usage`".to_string(),
    }
}

fn parse_agy_usage_summary(stdout: &str) -> String {
    let lines: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| {
            !l.is_empty()
                && !l.chars().all(|c| matches!(c, '-' | '=' | '─' | '━' | '|'))
        })
        .collect();

    let preferred = lines
        .iter()
        .find(|l| {
            let low = l.to_lowercase();
            low.contains('@')
                || low.contains('%')
                || low.contains("plan")
                || low.contains("plano")
                || low.contains("quota")
                || low.contains("credit")
                || low.contains("remaining")
        })
        .or_else(|| lines.first())
        .copied()
        .unwrap_or("Conta Antigravity conectada");

    format!("Assinatura ativa: {preferred}")
}

/// Opens the official `agy login` OAuth flow so the user can reconnect their Antigravity account.
pub fn launch_login(binary: &Path) {
    let args = vec!["login".to_string()];
    let mut cmd = build_hidden_std_command(binary, &args);
    let _ = cmd.spawn();
}

/// Switches the active Antigravity model, tears down any old session, and pre-warms
/// the new model in background so the next voice turn is already hot.
pub async fn switch_model_and_prewarm(binary: &Path, model: AgyModel) {
    set_model(model);
    let lock = AGY_SESSION.get_or_init(|| Mutex::new(None));
    let old = {
        let mut guard = lock.lock().await;
        guard.take()
    };
    if let Some(old_session) = old {
        terminate_session(old_session).await;
    }
    prewarm_session(binary).await;
}

/// Pre-warms the persistent `agy.exe` session in the background at app startup
/// WITHOUT holding the session Mutex during spawn, so user cancels never block.
pub async fn prewarm_session(binary: &Path) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }
    let desired_model = current_model();
    let lock = AGY_SESSION.get_or_init(|| Mutex::new(None));
    if lock.lock().await.is_some() {
        return;
    }
    if let Ok(session) = PersistentAgy::spawn(binary, desired_model, None).await {
        store_or_kill_session(lock, session).await;
    }
}

/// Explicitly terminates the background `agy.exe` process on app exit (zero zombie processes).
pub async fn shutdown_session() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    if let Some(lock) = AGY_SESSION.get()
        && let Ok(mut guard) = timeout(Duration::from_millis(500), lock.lock()).await
        && let Some(session) = guard.take()
    {
        drop(guard);
        terminate_session(session).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_agy_usage_skips_dividers_and_picks_meaningful_line() {
        let sample = "\n==================\nAntigravity Usage\n------------------\nAccount: marlon@example.com | Quota: 92% remaining\n";
        let summary = parse_agy_usage_summary(sample);
        assert!(summary.contains("marlon@example.com"));
        assert!(!summary.contains("==="));
    }

    #[test]
    fn dual_model_routing_escalates_for_vision_and_stuck_recovery() {
        // Fast chat uses HydrogenLow
        assert_eq!(
            select_model_for_turn(true, AgyModel::HydrogenLow, false, 1, 0),
            AgyModel::HydrogenLow
        );
        // Visual step 1 uses Planner (HydrogenMedium)
        assert_eq!(
            select_model_for_turn(true, AgyModel::HydrogenLow, true, 1, 0),
            AgyModel::HydrogenMedium
        );
        // No-change streak escalates to NeonMedium
        assert_eq!(
            select_model_for_turn(true, AgyModel::HydrogenLow, true, 2, 1),
            AgyModel::NeonMedium
        );
        // Disabled dual routing always honors manual selection
        assert_eq!(
            select_model_for_turn(false, AgyModel::HydrogenLow, true, 5, 2),
            AgyModel::HydrogenLow
        );
    }
}
