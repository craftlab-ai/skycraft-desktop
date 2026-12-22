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
use tokio::process::Command;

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

    let dummy_path = std::env::temp_dir().join("skycraft_frame.jpg");
    let raw = match provider {
        ProviderKind::Antigravity => {
            antigravity::invoke(&binary, &prompt, &dummy_path, guard).await?
        }
        ProviderKind::Claude => claude::invoke(&binary, &prompt, &dummy_path).await?,
        ProviderKind::Codex => codex::invoke(&binary, &prompt, &dummy_path).await?,
        ProviderKind::Gemini => gemini::invoke(&binary, &prompt, &dummy_path).await?,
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
    let raw = match provider {
        ProviderKind::Antigravity => {
            antigravity::invoke(&binary, &prompt, &ctx.frame.path, guard).await?
        }
        ProviderKind::Claude => claude::invoke(&binary, &prompt, &ctx.frame.path).await?,
        ProviderKind::Codex => codex::invoke(&binary, &prompt, &ctx.frame.path).await?,
        ProviderKind::Gemini => gemini::invoke(&binary, &prompt, &ctx.frame.path).await?,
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

    format!(
        r#"Você é o Skycraft, um agente desktop preciso rodando no Windows.
OBJETIVO DO USUÁRIO: {goal}
PASSO ATUAL: {step}/{max_steps}
RESOLUÇÃO REAL DA TELA: {sw}x{sh} pixels (todas as coordenadas x,y DEVEM estar na resolução real da tela).
JANELA ATIVA: "{window}"
SCREENSHOT ATUAL: {img_path}

ELEMENTOS INTERATIVOS DETECTADOS (Windows UI Automation — coordenadas x,y exatas na tela):
{ui_json}

HISTÓRICO DE AÇÕES JÁ EXECUTADAS:
{history}

INSTRUÇÕES OBRIGATÓRIAS:
1. Se o usuário estiver apenas conversando ou fazendo uma pergunta, responda imediatamente com:
   {{"thought": "conversa", "actions": [{{"type": "reply", "message": "sua resposta curta e natural em português"}}]}}
2. Para tarefas no PC, você PODE e DEVE agrupar uma SEQUÊNCIA de ações rápidas em `actions` no mesmo turno (ex: abrir app via Win+R, esperar 300ms, digitar nome + Enter, esperar 700ms, digitar texto, e terminar com `done`). Isso torna a execução 5x mais rápida!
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
- {{"type": "ui_click", "name": "nome exato do botão/aba na lista de UI Automation (clica sem mover mouse)"}}
- {{"type": "ui_type", "name": "nome exato do campo na lista de UI Automation", "text": "texto"}}
- {{"type": "click", "x": 100, "y": 200}}
- {{"type": "double_click", "x": 100, "y": 200}}
- {{"type": "right_click", "x": 100, "y": 200}}
- {{"type": "move", "x": 100, "y": 200}}
- {{"type": "type_text", "text": "texto aqui", "press_enter": true}}
- {{"type": "hotkey", "keys": ["win", "r"]}}
- {{"type": "scroll", "delta": -3}}
- {{"type": "wait", "ms": 400}}
- {{"type": "done", "message": "resumo curto falado do que foi concluído"}}"#,
        goal = ctx.goal,
        step = ctx.step_index,
        max_steps = ctx.max_steps,
        sw = ctx.frame.screen_width,
        sh = ctx.frame.screen_height,
        window = ctx.ui_snapshot.active_window,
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

/// Extracts and deserializes the JSON decision even if wrapped in markdown code fences.
pub fn parse_decision(raw: &str) -> Result<AgentDecision> {
    let trimmed = raw.trim();
    if let Ok(direct) = serde_json::from_str::<AgentDecision>(trimmed) {
        return Ok(direct);
    }

    let start = trimmed
        .find('{')
        .ok_or_else(|| anyhow!("Resposta da IA não contém JSON válido: {trimmed}"))?;
    let end = trimmed
        .rfind('}')
        .ok_or_else(|| anyhow!("JSON incompleto na resposta da IA: {trimmed}"))?;

    let slice = &trimmed[start..=end];
    serde_json::from_str::<AgentDecision>(slice)
        .with_context(|| format!("Falha ao interpretar JSON da IA:\n{slice}"))
}
