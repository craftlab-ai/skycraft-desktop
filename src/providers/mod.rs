pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod gemini;

use crate::capture::CapturedFrame;
use crate::control::AgentDecision;
use crate::safety::SafetyGuard;
use crate::ui_tree::UiSnapshot;
use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{Duration, timeout};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    Antigravity,
    Claude,
    Codex,
    Gemini,
}

impl ProviderKind {
    pub fn label(self) -> &'static str {
        match self {
            ProviderKind::Antigravity => "Hydrogen (AGY)",
            ProviderKind::Claude => "Claude",
            ProviderKind::Codex => "Codex (ChatGPT)",
            ProviderKind::Gemini => "Gemini",
        }
    }

    pub fn binary_name(self) -> &'static str {
        match self {
            ProviderKind::Antigravity => "agy",
            ProviderKind::Claude => "claude",
            ProviderKind::Codex => "codex",
            ProviderKind::Gemini => "gemini",
        }
    }

    pub fn detect_binary(self) -> Option<PathBuf> {
        which::which(self.binary_name()).ok()
    }

    pub fn install_hint(self) -> &'static str {
        match self {
            ProviderKind::Antigravity => "Antigravity CLI (`agy`) usando Gemini Hydrogen (Medium)",
            ProviderKind::Claude => "Instale o Claude Code CLI e rode `claude login`",
            ProviderKind::Codex => "Instale via `npm i -g @openai/codex` e rode `codex login`",
            ProviderKind::Gemini => "Instale via `npm i -g @google/gemini-cli` e rode `gemini`",
        }
    }
}

pub struct StepContext<'a> {
    pub goal: &'a str,
    pub step_index: usize,
    pub max_steps: usize,
    pub frame: &'a CapturedFrame,
    pub ui_snapshot: &'a UiSnapshot,
    pub history: &'a [String],
    pub open_windows: &'a [String],
    pub suggested_apps: &'a [String],
}

/// Full Antigravity Power Mode: lets `agy.exe` use its entire native toolset
/// (autonomous browser `browser_subagent`, `open_browser_url`, `search_web`, skills, MCPs,
/// file tools, terminal) and return a concise natural Portuguese spoken response.
pub async fn request_antigravity_full(
    goal: &str,
    history: &[String],
    guard: &SafetyGuard,
) -> Result<String> {
    let binary = ProviderKind::Antigravity.detect_binary().ok_or_else(|| {
        anyhow!(
            "Antigravity CLI (agy) não encontrado no PATH. {}",
            ProviderKind::Antigravity.install_hint()
        )
    })?;

    let hist = if history.is_empty() {
        "Nenhum.".to_string()
    } else {
        history.join("\n")
    };

    let prompt = format!(
        r#"Você é o Skycraft rodando com o poder completo do Antigravity (navegador autônomo, pesquisa web, skills, MCPs e base de conhecimento do Gemini).
HISTÓRICO RECENTE DA CONVERSA POR VOZ:
{hist}

PEDIDO DO USUÁRIO POR VOZ:
"{goal}"

INSTRUÇÕES:
1. Use livremente suas ferramentas nativas do Antigravity (incluindo o navegador autônomo `browser_subagent`, `open_browser_url`, `search_web`, leitura/escrita de arquivos, skills e MCPs) para resolver o pedido por completo.
2. Responda em português do Brasil de forma natural, direta e curta (no máximo 3 frases, sem markdown pesado), pois sua resposta será falada em voz alta pela bolinha do Skycraft."#
    );

    antigravity::invoke_with_timeout(&binary, &prompt, guard, 120).await
}

/// Fast conversational path: skips screenshot & UI Automation for instant ~1.5s voice replies.
pub async fn request_fast_chat(
    provider: ProviderKind,
    goal: &str,
    history: &[String],
    guard: &SafetyGuard,
) -> Result<AgentDecision> {
    let binary = provider.detect_binary().ok_or_else(|| {
        anyhow!(
            "{} CLI não encontrado no PATH. {}",
            provider.label(),
            provider.install_hint()
        )
    })?;

    let hist = if history.is_empty() {
        "Nenhum.".to_string()
    } else {
        history.join("\n")
    };

    let prompt = format!(
        r#"Você é o Skycraft, um assistente de voz rápido e amigável no Windows.
HISTÓRICO RECENTE:
{hist}

USUÁRIO DISSE: "{goal}"

Se for apenas conversa, cumprimento ou pergunta geral, responda de forma curta e natural em português (máximo 2 frases) usando:
{{"thought": "conversa direta", "actions": [{{"type": "reply", "message": "sua resposta aqui"}}]}}

Se o usuário estiver pedindo para mexer na tela/abrir aplicativo/clicar em algo, responda:
{{"thought": "precisa ver a tela", "actions": [{{"type": "wait", "ms": 100}}]}}

Responda APENAS o JSON."#
    );

    let raw = match provider {
        ProviderKind::Antigravity => antigravity::invoke(&binary, &prompt, None, guard).await?,
        ProviderKind::Claude => claude::invoke(&binary, &prompt, None, guard).await?,
        ProviderKind::Codex => codex::invoke(&binary, &prompt, None, guard).await?,
        ProviderKind::Gemini => gemini::invoke(&binary, &prompt, None, guard).await?,
    };

    parse_decision(&raw)
}

pub async fn request_next_action(
    provider: ProviderKind,
    ctx: &StepContext<'_>,
    guard: &SafetyGuard,
) -> Result<AgentDecision> {
    let binary = provider.detect_binary().ok_or_else(|| {
        anyhow!(
            "{} CLI não encontrado no PATH. {}",
            provider.label(),
            provider.install_hint()
        )
    })?;

    let prompt = build_agent_prompt(ctx);
    let img = Some(ctx.frame.path.as_path());
    let raw = match provider {
        ProviderKind::Antigravity => antigravity::invoke(&binary, &prompt, img, guard).await?,
        ProviderKind::Claude => claude::invoke(&binary, &prompt, img, guard).await?,
        ProviderKind::Codex => codex::invoke(&binary, &prompt, img, guard).await?,
        ProviderKind::Gemini => gemini::invoke(&binary, &prompt, img, guard).await?,
    };

    parse_decision(&raw)
}

pub fn build_agent_prompt(ctx: &StepContext<'_>) -> String {
    let ui_json = serde_json::to_string(&ctx.ui_snapshot.elements).unwrap_or_else(|_| "[]".into());
    let history_block = if ctx.history.is_empty() {
        "Nenhuma ação executada ainda.".to_string()
    } else {
        ctx.history.join("\n")
    };
    let open_windows_block = if ctx.open_windows.is_empty() {
        "Nenhuma listada.".to_string()
    } else {
        ctx.open_windows.join(" | ")
    };
    let apps_block = if ctx.suggested_apps.is_empty() {
        "Índice local disponível via launch_app.".to_string()
    } else {
        ctx.suggested_apps.join(", ")
    };

    format!(
        r#"Você é o Skycraft, um agente desktop preciso rodando no Windows.
OBJETIVO DO USUÁRIO: {goal}
PASSO ATUAL: {step}/{max_steps}
RESOLUÇÃO REAL DA TELA: {sw}x{sh} pixels (todas as coordenadas x,y DEVEM estar na resolução real da tela).
JANELA ATIVA: "{window}"
JANELAS ABERTAS: {open_windows}
APPS INSTALADOS RELEVANTES: {suggested_apps}
SCREENSHOT ATUAL: {img_path}

ELEMENTOS INTERATIVOS DETECTADOS (Windows UI Automation — coordenadas x,y exatas na tela):
{ui_json}

HISTÓRICO DE AÇÕES JÁ EXECUTADAS:
{history}

INSTRUÇÕES OBRIGATÓRIAS:
1. Se o usuário estiver apenas conversando ou fazendo uma pergunta, responda imediatamente com:
   {{"thought": "conversa", "actions": [{{"type": "reply", "message": "sua resposta curta e natural em português"}}]}}
2. Para abrir ou trocar de aplicativo, USE SEMPRE `launch_app` ou `focus_window` (NUNCA aperte Win+R ou clique no Menu Iniciar!). Você PODE e DEVE agrupar uma SEQUÊNCIA de ações rápidas em `actions` no mesmo turno (ex: `launch_app`, `wait` 600ms, digitar texto ou `ui_click`, e terminar com `done`). Isso torna a execução 5x mais rápida!
3. Se alguma ação for de risco (enviar mensagem/e-mail, apagar arquivo, fechar app com Alt+F4, comprar/pagar), defina `"needs_confirmation": true` e `"confirm_prompt": "descrição curta do que vai fazer"`.
4. Prefira sempre as coordenadas exatas (x, y) de UI Automation acima quando disponíveis.
5. Responda EXCLUSIVAMENTE com UM objeto JSON válido (sem texto extra antes ou depois):
{{
  "thought": "explicação curta em português",
  "needs_confirmation": false,
  "confirm_prompt": null,
  "actions": [ <UMA OU MAIS AÇÕES EM SEQUÊNCIA> ]
}}

AÇÕES PERMITIDAS:
- {{"type": "reply", "message": "resposta direta falada para conversar com o usuário"}}
- {{"type": "launch_app", "query": "nome do app instalado (abre ou foca instantaneamente via índice local)"}}
- {{"type": "focus_window", "target": "título ou nome do processo de uma janela já aberta"}}
- {{"type": "ui_click", "name": "nome exato do botão/aba na lista de UI Automation (clica sem mover mouse)"}}
- {{"type": "ui_type", "name": "nome exato do campo na lista de UI Automation", "text": "texto"}}
- {{"type": "click", "x": 100, "y": 200}}
- {{"type": "double_click", "x": 100, "y": 200}}
- {{"type": "right_click", "x": 100, "y": 200}}
- {{"type": "move", "x": 100, "y": 200}}
- {{"type": "type_text", "text": "texto aqui", "press_enter": true}}
- {{"type": "hotkey", "keys": ["ctrl", "k"]}}
- {{"type": "scroll", "delta": -3}}
- {{"type": "wait", "ms": 400}}
- {{"type": "done", "message": "resumo curto falado do que foi concluído"}}"#,
        goal = ctx.goal,
        step = ctx.step_index,
        max_steps = ctx.max_steps,
        sw = ctx.frame.screen_width,
        sh = ctx.frame.screen_height,
        window = ctx.ui_snapshot.active_window,
        open_windows = open_windows_block,
        suggested_apps = apps_block,
        img_path = ctx.frame.path.display(),
        ui_json = ui_json,
        history = history_block,
    )
}

/// Builds a Tokio Command that cleanly handles .exe, .cmd/.bat, and .ps1 binaries on Windows
/// without flashing a console window.
pub fn build_hidden_command(binary: &Path, args: &[String]) -> Command {
    let ext = binary
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let mut cmd = if ext == "cmd" || ext == "bat" {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(binary);
        for a in args {
            c.arg(a);
        }
        c
    } else if ext == "ps1" {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(binary);
        for a in args {
            c.arg(a);
        }
        c
    } else {
        let mut c = Command::new(binary);
        for a in args {
            c.arg(a);
        }
        c
    };

    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd
}

/// Builds a standard blocking `std::process::Command` handling `.exe`, `.cmd`/`.bat`, and `.ps1`
/// on Windows without flashing a console window.
pub fn build_hidden_std_command(binary: &Path, args: &[String]) -> std::process::Command {
    let ext = binary
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let mut cmd = if ext == "cmd" || ext == "bat" {
        let mut c = std::process::Command::new("cmd");
        c.arg("/C").arg(binary);
        for a in args {
            c.arg(a);
        }
        c
    } else if ext == "ps1" {
        let mut c = std::process::Command::new("powershell");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(binary);
        for a in args {
            c.arg(a);
        }
        c
    } else {
        let mut c = std::process::Command::new(binary);
        for a in args {
            c.arg(a);
        }
        c
    };

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd
}

/// Terminates a Windows process AND its entire child tree (critical for `.cmd`/`.bat` shims
/// that spawn `node.exe` grandchildren, which `kill_on_drop` alone would leave orphaned).
pub fn kill_process_tree(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = cmd.spawn().and_then(|mut c| c.wait());
    }
}

/// Runs a one-shot CLI subprocess with `kill_on_drop(true)`, full process-tree cleanup on
/// timeout/cancel, 45s timeout covering both `stdin` write and output wait, and instant
/// `Notify`-driven `tokio::select!` cancellation.
pub async fn run_cancellable_cli(
    mut cmd: Command,
    stdin_payload: &str,
    guard: &SafetyGuard,
    label: &str,
) -> Result<String> {
    if guard.is_killed() {
        return Err(anyhow!("Interrompido pelo usuário"));
    }

    cmd.kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Falha ao iniciar processo do {label} CLI"))?;
    let pid = child.id();

    let payload_bytes = stdin_payload.as_bytes();
    let io_fut = async {
        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(payload_bytes).await
                && e.kind() != std::io::ErrorKind::BrokenPipe
            {
                return Err(anyhow!("Falha ao enviar prompt para stdin do {label}: {e}"));
            }
            drop(stdin);
        }
        child
            .wait_with_output()
            .await
            .map_err(|e| anyhow!("Erro aguardando {label} CLI: {e}"))
    };

    let output = tokio::select! {
        res = timeout(Duration::from_secs(45), io_fut) => {
            match res {
                Ok(Ok(out)) => out,
                Ok(Err(e)) => {
                    kill_process_tree(pid);
                    return Err(e);
                }
                Err(_) => {
                    kill_process_tree(pid);
                    return Err(anyhow!("Timeout (45s) aguardando resposta do {label} CLI"));
                }
            }
        }
        _ = guard.cancelled() => {
            kill_process_tree(pid);
            return Err(anyhow!("Interrompido pelo usuário"));
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(anyhow!(
            "{label} CLI falhou ({}): {} {}",
            output.status,
            stderr.trim(),
            stdout.trim()
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Extracts and deserializes `AgentDecision` even if the model wraps it in markdown fences
/// or includes extra prose containing `{}` characters before/after the JSON.
pub fn parse_decision(raw: &str) -> Result<AgentDecision> {
    let trimmed = raw.trim();
    if let Ok(direct) = serde_json::from_str::<AgentDecision>(trimmed) {
        return Ok(direct);
    }

    // 1. Try fenced ```json ... ``` blocks first
    if let Some(fence_start) = trimmed.find("```json") {
        let after = &trimmed[fence_start + 7..];
        if let Some(fence_end) = after.find("```") {
            let candidate = after[..fence_end].trim();
            if let Ok(parsed) = serde_json::from_str::<AgentDecision>(candidate) {
                return Ok(parsed);
            }
        }
    }

    // 2. Scan balanced `{ ... }` objects respecting string quotes & escapes
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut depth = 0usize;
            let mut in_str = false;
            let mut escaped = false;
            let mut j = i;
            while j < bytes.len() {
                let b = bytes[j];
                if in_str {
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'{' => depth += 1,
                        b'}' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                let slice = &trimmed[i..=j];
                                if let Ok(parsed) = serde_json::from_str::<AgentDecision>(slice) {
                                    return Ok(parsed);
                                }
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                j += 1;
            }
        }
        i += 1;
    }

    Err(anyhow!("Resposta da IA não contém JSON válido: {trimmed}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_decision_handles_fenced_and_prose_with_braces() {
        let fenced = "Claro! Aqui está:\n```json\n{\"thought\":\"ok\",\"actions\":[{\"type\":\"reply\",\"message\":\"Olá!\"}]}\n```";
        let d1 = parse_decision(fenced).expect("should parse fenced json");
        assert_eq!(d1.thought, "ok");

        let noisy = "Nota {ignorar}: {\"thought\":\"com \\\"aspas\\\"\",\"actions\":[{\"type\":\"done\",\"message\":\"Pronto\"}]} fim {x}";
        let d2 = parse_decision(noisy).expect("should parse balanced json");
        assert!(d2.thought.contains("aspas"));
    }

    #[test]
    fn parse_decision_rejects_plain_text() {
        assert!(parse_decision("Apenas texto sem JSON").is_err());
    }

    #[test]
    fn parse_decision_supports_launch_app_and_focus_window() {
        let raw = r#"{"thought":"abrir e focar","actions":[{"type":"launch_app","query":"Spotify"},{"type":"focus_window","target":"Chrome"}]}"#;
        let d = parse_decision(raw).expect("should parse OS primitives");
        let (_, actions, _, _) = d.into_action_list();
        assert_eq!(actions.len(), 2);
        assert!(actions[0].is_mutating());
        assert!(actions[1].is_mutating());
    }
}
