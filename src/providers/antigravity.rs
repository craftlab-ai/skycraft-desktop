use crate::providers::build_hidden_command;
use crate::safety::SafetyGuard;
use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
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

static AGY_SESSION: OnceLock<Mutex<Option<PersistentAgy>>> = OnceLock::new();
static ACTIVE_MODEL: OnceLock<std::sync::Mutex<AgyModel>> = OnceLock::new();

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

impl PersistentAgy {
    /// Spawns `agy.exe` in persistent `stream-json` mode with full access to Antigravity's
    /// autonomous browser (`browser_subagent`), web search, skills, MCPs, and workspace knowledge.
    async fn spawn(binary: &Path, model: AgyModel) -> Result<Self> {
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
        let _ = timeout(Duration::from_secs(20), reader.read_line(&mut init_line)).await;

        Ok(Self {
            model,
            child,
            stdin,
            stdout: reader,
        })
    }

    async fn send_turn(
        &mut self,
        prompt: &str,
        guard: &SafetyGuard,
        turn_timeout_secs: u64,
    ) -> Result<String> {
        let payload = serde_json::json!({
            "event": "user",
            "message": {
                "role": "user",
                "content": prompt
            }
        });
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');

        self.stdin
            .write_all(line.as_bytes())
            .await
            .context("Falha ao enviar turno para sessão agy")?;
        self.stdin.flush().await?;

        let mut response_text = String::new();
        let mut buf = String::new();

        let read_fut = async {
            loop {
                buf.clear();
                let n = self.stdout.read_line(&mut buf).await?;
                if n == 0 {
                    return Err(anyhow!("Sessão agy encerrou inesperadamente"));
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
                        return Err(anyhow!("Antigravity erro: {err}"));
                    }
                    if let Some(resp) = res.and_then(|r| r.get("response")).and_then(|s| s.as_str())
                    {
                        response_text = resp.to_string();
                    }
                    return Ok(response_text);
                }
            }
        };

        let kill_fut = async {
            while !guard.is_killed() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };

        tokio::select! {
            res = timeout(Duration::from_secs(turn_timeout_secs), read_fut) => {
                match res {
                    Ok(inner) => inner,
                    Err(_) => Err(anyhow!("Timeout ({turn_timeout_secs}s) aguardando resposta do Antigravity")),
                }
            }
            _ = kill_fut => {
                Err(anyhow!("Interrompido pelo usuário"))
            }
        }
    }
}

/// Calls the persistent warm `agy.exe` session using the currently selected Antigravity model.
/// Supports extended timeout (`120s`) when running full autonomous browser/skills workflows.
pub async fn invoke_with_timeout(
    binary: &Path,
    prompt: &str,
    guard: &SafetyGuard,
    turn_timeout_secs: u64,
) -> Result<String> {
    let desired_model = current_model();
    let lock = AGY_SESSION.get_or_init(|| Mutex::new(None));
    let kill_wait = async {
        while !guard.is_killed() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };

    // Take existing session out of Mutex so we NEVER hold the lock during `spawn()`
    let existing = {
        let mut session_guard = tokio::select! {
            g = lock.lock() => g,
            _ = kill_wait => return Err(anyhow!("Interrompido pelo usuário")),
        };
        if guard.is_killed() {
            return Err(anyhow!("Interrompido pelo usuário"));
        }
        session_guard.take()
    };

    let mut session = match existing {
        Some(s) if s.model == desired_model => s,
        Some(mut old) => {
            let _ = old.child.kill().await;
            PersistentAgy::spawn(binary, desired_model).await?
        }
        None => PersistentAgy::spawn(binary, desired_model).await?,
    };

    if guard.is_killed() {
        let _ = session.child.kill().await;
        return Err(anyhow!("Interrompido pelo usuário"));
    }

    match session.send_turn(prompt, guard, turn_timeout_secs).await {
        Ok(resp) => {
            let mut session_guard = lock.lock().await;
            if session_guard.is_none() {
                *session_guard = Some(session);
            } else {
                let _ = session.child.kill().await;
            }
            Ok(resp)
        }
        Err(e) if guard.is_killed() => {
            let _ = session.child.kill().await;
            Err(e)
        }
        Err(_) => {
            let _ = session.child.kill().await;
            if guard.is_killed() {
                return Err(anyhow!("Interrompido pelo usuário"));
            }
            let mut fresh = PersistentAgy::spawn(binary, desired_model).await?;
            let resp = fresh.send_turn(prompt, guard, turn_timeout_secs).await;
            match resp {
                Ok(text) => {
                    let mut session_guard = lock.lock().await;
                    if session_guard.is_none() {
                        *session_guard = Some(fresh);
                    } else {
                        let _ = fresh.child.kill().await;
                    }
                    Ok(text)
                }
                Err(err) => {
                    let _ = fresh.child.kill().await;
                    Err(err)
                }
            }
        }
    }
}

pub async fn invoke(
    binary: &Path,
    prompt: &str,
    _image_path: &Path,
    guard: &SafetyGuard,
) -> Result<String> {
    invoke_with_timeout(binary, prompt, guard, 45).await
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
    let mut cmd = std::process::Command::new(binary);
    cmd.arg("login");
    let _ = cmd.spawn();
}

/// Switches the active Antigravity model, tears down any old session, and pre-warms
/// the new model in background so the next voice turn is already hot.
pub async fn switch_model_and_prewarm(binary: &Path, model: AgyModel) {
    set_model(model);
    let lock = AGY_SESSION.get_or_init(|| Mutex::new(None));
    {
        let mut guard = lock.lock().await;
        if let Some(mut old) = guard.take() {
            let _ = old.child.kill().await;
        }
    }
    prewarm_session(binary).await;
}

/// Pre-warms the persistent `agy.exe` session in the background at app startup
/// WITHOUT holding the session Mutex during spawn, so user cancels never block.
pub async fn prewarm_session(binary: &Path) {
    let desired_model = current_model();
    let lock = AGY_SESSION.get_or_init(|| Mutex::new(None));
    if lock.lock().await.is_some() {
        return;
    }
    if let Ok(mut session) = PersistentAgy::spawn(binary, desired_model).await {
        let mut session_guard = lock.lock().await;
        if session_guard.is_none() {
            *session_guard = Some(session);
        } else {
            let _ = session.child.kill().await;
        }
    }
}

/// Explicitly terminates the background `agy.exe` process on app exit (zero zombie processes).
pub async fn shutdown_session() {
    if let Some(lock) = AGY_SESSION.get()
        && let Ok(mut guard) = timeout(Duration::from_millis(500), lock.lock()).await
        && let Some(mut session) = guard.take()
    {
        let _ = session.child.kill().await;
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
}
