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

struct PersistentAgy {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

static AGY_SESSION: OnceLock<Mutex<Option<PersistentAgy>>> = OnceLock::new();

impl PersistentAgy {
    async fn spawn(binary: &Path) -> Result<Self> {
        let args = vec![
            "--model".to_string(),
            "gemini-4-hydrogen-low".to_string(),
            "--input-format".to_string(),
            "stream-json".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--disable-slash-commands".to_string(),
            "--dangerously-skip-permissions".to_string(),
        ];

        let mut cmd = build_hidden_command(binary, &args);
        cmd.current_dir(std::env::temp_dir())
            .kill_on_drop(true)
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
            child,
            stdin,
            stdout: reader,
        })
    }

    async fn send_turn(&mut self, prompt: &str, guard: &SafetyGuard) -> Result<String> {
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
            res = timeout(Duration::from_secs(45), read_fut) => {
                match res {
                    Ok(inner) => inner,
                    Err(_) => Err(anyhow!("Timeout (45s) aguardando resposta do Hydrogen (AGY)")),
                }
            }
            _ = kill_fut => {
                Err(anyhow!("Interrompido pelo usuário"))
            }
        }
    }
}

/// Calls the persistent warm `agy.exe` session (`gemini-4-hydrogen-medium`) for ~1.5s turns.
/// Cancels immediately if `guard.is_killed()` triggers mid-turn and cleanly kills the child.
pub async fn invoke(
    binary: &Path,
    prompt: &str,
    _image_path: &Path,
    guard: &SafetyGuard,
) -> Result<String> {
    let lock = AGY_SESSION.get_or_init(|| Mutex::new(None));
    let kill_wait = async {
        while !guard.is_killed() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };

    let mut session_guard = tokio::select! {
        g = lock.lock() => g,
        _ = kill_wait => return Err(anyhow!("Interrompido pelo usuário")),
    };

    if guard.is_killed() {
        return Err(anyhow!("Interrompido pelo usuário"));
    }

    if session_guard.is_none() {
        *session_guard = Some(PersistentAgy::spawn(binary).await?);
    }

    if let Some(session) = session_guard.as_mut() {
        match session.send_turn(prompt, guard).await {
            Ok(resp) => return Ok(resp),
            Err(e) if guard.is_killed() => {
                // Drop and kill the interrupted child so the next command starts clean
                if let Some(mut old) = session_guard.take() {
                    let _ = old.child.kill().await;
                }
                return Err(e);
            }
            Err(_) => {
                if let Some(mut old) = session_guard.take() {
                    let _ = old.child.kill().await;
                }
                let mut fresh = PersistentAgy::spawn(binary).await?;
                let resp = fresh.send_turn(prompt, guard).await?;
                *session_guard = Some(fresh);
                return Ok(resp);
            }
        }
    }

    Err(anyhow!("Sessão persistente do Antigravity indisponível"))
}

/// Pre-warms the persistent `agy.exe` session in the background at app startup
/// WITHOUT holding the session Mutex during spawn, so user cancels never block.
pub async fn prewarm_session(binary: &Path) {
    let lock = AGY_SESSION.get_or_init(|| Mutex::new(None));
    if lock.lock().await.is_some() {
        return;
    }
    if let Ok(mut session) = PersistentAgy::spawn(binary).await {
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
