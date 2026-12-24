pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod gemini;
pub mod ollama;

use crate::capture::CapturedFrame;
use crate::control::{AgentDecision, DesktopAction};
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
    LocalOllama,
}

impl ProviderKind {
    pub const ALL: [ProviderKind; 5] = [
        ProviderKind::Antigravity,
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Gemini,
        ProviderKind::LocalOllama,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ProviderKind::Antigravity => "Hydrogen (AGY)",
            ProviderKind::Claude => "Claude",
            ProviderKind::Codex => "Codex (ChatGPT)",
            ProviderKind::Gemini => "Gemini",
            ProviderKind::LocalOllama => "Local (Ollama)",
        }
    }

    pub fn binary_name(self) -> &'static str {
        match self {
            ProviderKind::Antigravity => "agy",
            ProviderKind::Claude => "claude",
            ProviderKind::Codex => "codex",
            ProviderKind::Gemini => "gemini",
            ProviderKind::LocalOllama => "ollama",
        }
    }

    pub fn detect_binary(self) -> Option<PathBuf> {
        which::which(self.binary_name()).ok()
    }

    pub fn is_available(self) -> bool {
        match self {
            ProviderKind::LocalOllama => ollama::is_local_server_reachable(),
            _ => self.detect_binary().is_some(),
        }
    }

    pub fn install_hint(self) -> &'static str {
        match self {
            ProviderKind::Antigravity => "Antigravity CLI (`agy`) usando Gemini Hydrogen / Neon",
            ProviderKind::Claude => "Instale o Claude Code CLI e rode `claude login`",
            ProviderKind::Codex => "Instale via `npm i -g @openai/codex` e rode `codex login`",
            ProviderKind::Gemini => "Instale via `npm i -g @google/gemini-cli` e rode `gemini`",
            ProviderKind::LocalOllama => {
                "Rode Ollama (http://127.0.0.1:11434) ou LM Studio (SKYCRAFT_LOCAL_URL / SKYCRAFT_LOCAL_MODEL)"
            }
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
    pub som_table: &'a str,
    pub ring_summary: Option<&'a str>,
    pub steering_notes: &'a [String],
    pub no_change_streak: usize,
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

    let fast_model = antigravity::select_model_for_turn(
        antigravity::dual_routing_enabled(),
        antigravity::current_model(),
        false,
        1,
        0,
    );
    antigravity::invoke_with_model_and_stream(&binary, &prompt, Some(fast_model), guard, 120, |_| {})
        .await
}

/// Fast conversational path: skips screenshot & UI Automation for instant ~1.5s voice replies.
pub async fn request_fast_chat(
    provider: ProviderKind,
    goal: &str,
    history: &[String],
    guard: &SafetyGuard,
) -> Result<AgentDecision> {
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

    let raw = if provider == ProviderKind::LocalOllama {
        ollama::invoke(&prompt, None, guard).await?
    } else {
        let binary = provider.detect_binary().ok_or_else(|| {
            anyhow!(
                "{} CLI não encontrado no PATH. {}",
                provider.label(),
                provider.install_hint()
            )
        })?;
        match provider {
            ProviderKind::Antigravity => {
                let fast_model = antigravity::select_model_for_turn(
                    antigravity::dual_routing_enabled(),
                    antigravity::current_model(),
                    false,
                    1,
                    0,
                );
                antigravity::invoke_with_model_and_stream(
                    &binary,
                    &prompt,
                    Some(fast_model),
                    guard,
                    45,
                    |_| {},
                )
                .await?
            }
            ProviderKind::Claude => claude::invoke(&binary, &prompt, None, guard).await?,
            ProviderKind::Codex => codex::invoke(&binary, &prompt, None, guard).await?,
            ProviderKind::Gemini => gemini::invoke(&binary, &prompt, None, guard).await?,
            ProviderKind::LocalOllama => unreachable!(),
        }
    };

    parse_decision(&raw)
}

/// Requests the next desktop action batch with dual-model routing and incremental streaming extraction.
/// Calls `on_stream_action` for each safe action parsed mid-stream (only when the model hasn't flagged
/// `needs_confirmation: true` and the action passes `SafetyGuard`). Returns the full `AgentDecision`
/// and the count of actions already dispatched via streaming so `agent.rs` never executes them twice.
pub async fn request_next_action_streaming<F>(
    provider: ProviderKind,
    ctx: &StepContext<'_>,
    guard: &SafetyGuard,
    mut on_stream_action: F,
) -> Result<(AgentDecision, usize)>
where
    F: FnMut(DesktopAction) -> bool,
{
    let prompt = build_agent_prompt(ctx);
    let img = Some(ctx.frame.path.as_path());
    let mut streamed_count = 0usize;

    let raw = if provider == ProviderKind::LocalOllama {
        ollama::invoke(&prompt, img, guard).await?
    } else {
        let binary = provider.detect_binary().ok_or_else(|| {
            anyhow!(
                "{} CLI não encontrado no PATH. {}",
                provider.label(),
                provider.install_hint()
            )
        })?;
        match provider {
            ProviderKind::Antigravity => {
                let chosen_model = antigravity::select_model_for_turn(
                    antigravity::dual_routing_enabled(),
                    antigravity::current_model(),
                    true,
                    ctx.step_index,
                    ctx.no_change_streak,
                );
                let mut extractor = StreamingActionExtractor::new();
                let mut streaming_halted = false;
                antigravity::invoke_with_model_and_stream(
                    &binary,
                    &prompt,
                    Some(chosen_model),
                    guard,
                    45,
                    |chunk| {
                        if streaming_halted || guard.is_killed() {
                            return;
                        }
                        for act in extractor.push_chunk(chunk) {
                            if guard.detect_risky_action(&act).is_some()
                                || matches!(act, DesktopAction::Done { .. } | DesktopAction::Reply { .. })
                            {
                                streaming_halted = true;
                                break;
                            }
                            if on_stream_action(act) {
                                streamed_count += 1;
                            } else {
                                streaming_halted = true;
                                break;
                            }
                        }
                    },
                )
                .await?
            }
            ProviderKind::Claude => claude::invoke(&binary, &prompt, img, guard).await?,
            ProviderKind::Codex => codex::invoke(&binary, &prompt, img, guard).await?,
            ProviderKind::Gemini => gemini::invoke(&binary, &prompt, img, guard).await?,
            ProviderKind::LocalOllama => unreachable!(),
        }
    };

    Ok((parse_decision(&raw)?, streamed_count))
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
    let som_block = if ctx.som_table.is_empty() {
        String::new()
    } else {
        format!(
            "\nMARCAÇÕES VISUAIS SET-OF-MARKS (badges [id] desenhados no screenshot — use `som_click`):\n{}\n",
            ctx.som_table
        )
    };
    let ring_block = ctx
        .ring_summary
        .map(|s| format!("\n{s}\n"))
        .unwrap_or_default();
    let steering_block = if ctx.steering_notes.is_empty() {
        String::new()
    } else {
        format!(
            "\nAJUSTES DO USUÁRIO EM TEMPO REAL (PRIORIDADE MÁXIMA — REDIRECIONE AGORA):\n{}\n",
            ctx.steering_notes.join("\n")
        )
    };

    format!(
        r#"Você é o Skycraft, um agente desktop preciso rodando no Windows.
OBJETIVO DO USUÁRIO: {goal}
PASSO ATUAL: {step}/{max_steps}
RESOLUÇÃO REAL DA TELA: {sw}x{sh} pixels (todas as coordenadas x,y DEVEM estar na resolução real da tela).
JANELA ATIVA: "{window}"
JANELAS ABERTAS: {open_windows}
APPS INSTALADOS RELEVANTES: {suggested_apps}
SCREENSHOT ATUAL: {img_path}{ring_block}{steering_block}

ELEMENTOS INTERATIVOS DETECTADOS (Windows UI Automation — coordenadas x,y exatas na tela):
{ui_json}{som_block}

HISTÓRICO DE AÇÕES JÁ EXECUTADAS:
{history}

INSTRUÇÕES OBRIGATÓRIAS:
1. Se o usuário estiver apenas conversando ou fazendo uma pergunta, responda imediatamente com:
   {{"thought": "conversa", "actions": [{{"type": "reply", "message": "sua resposta curta e natural em português"}}]}}
2. Para abrir ou trocar de aplicativo, USE SEMPRE `launch_app` ou `focus_window` (NUNCA aperte Win+R ou clique no Menu Iniciar!). Você PODE e DEVE agrupar uma SEQUÊNCIA de ações rápidas em `actions` no mesmo turno (ex: `launch_app`, `wait` 600ms, digitar texto ou `ui_click`, e terminar com `done`). Isso torna a execução 5x mais rápida!
3. Se o usuário pedir para APENAS MOSTRAR, EXPLICAR ou GUIAR onde fica algo ("me mostra onde clicar", "me guia", "destaca na tela"), use `annotate_box`, `annotate_arrow` ou `annotate_label` (Modo Guia sem clicar!) e finalize com `done`.
4. Se alguma ação for de risco (enviar mensagem/e-mail, apagar arquivo, fechar app com Alt+F4, comprar/pagar), defina `"needs_confirmation": true` e `"confirm_prompt": "descrição curta do que vai fazer"`.
5. Prefira sempre `som_click` (quando houver badges Set-of-Marks `[id]`) ou coordenadas exatas (x, y) de UI Automation acima quando disponíveis.
6. Responda EXCLUSIVAMENTE com UM objeto JSON válido (sem texto extra antes ou depois):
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
- {{"type": "som_click", "id": 1}}
- {{"type": "ui_click", "name": "nome exato do botão/aba na lista de UI Automation (clica sem mover mouse)"}}
- {{"type": "ui_type", "name": "nome exato do campo na lista de UI Automation", "text": "texto"}}
- {{"type": "click", "x": 100, "y": 200}}
- {{"type": "double_click", "x": 100, "y": 200}}
- {{"type": "right_click", "x": 100, "y": 200}}
- {{"type": "move", "x": 100, "y": 200}}
- {{"type": "type_text", "text": "texto aqui", "press_enter": true}}
- {{"type": "hotkey", "keys": ["ctrl", "k"]}}
- {{"type": "scroll", "delta": -3}}
- {{"type": "annotate_box", "x": 100, "y": 200, "width": 160, "height": 44, "label": "Clique aqui", "color": "cyan", "ttl_ms": 8000}}
- {{"type": "annotate_arrow", "from_x": 50, "from_y": 150, "to_x": 120, "to_y": 210, "label": "Aqui", "color": "amber", "ttl_ms": 8000}}
- {{"type": "annotate_label", "x": 100, "y": 180, "text": "Passo 1: ative esta opção", "color": "green", "ttl_ms": 8000}}
- {{"type": "clear_annotations"}}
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
        ring_block = ring_block,
        steering_block = steering_block,
        ui_json = ui_json,
        som_block = som_block,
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

/// Incremental JSON streaming extractor for `"actions": [ { ... }, { ... } ]`.
/// Yields complete `DesktopAction` values as soon as each element closes in the stream,
/// while aborting streaming immediately if `"needs_confirmation": true` appears in the stream.
pub struct StreamingActionExtractor {
    buffer: String,
    actions_array_start: Option<usize>,
    scan_cursor: usize,
    halted_for_confirmation: bool,
}

impl StreamingActionExtractor {
    pub fn new() -> Self {
        Self {
            buffer: String::new(),
            actions_array_start: None,
            scan_cursor: 0,
            halted_for_confirmation: false,
        }
    }

    pub fn push_chunk(&mut self, chunk: &str) -> Vec<DesktopAction> {
        self.buffer.push_str(chunk);
        if self.halted_for_confirmation {
            return Vec::new();
        }
        // If model flagged needs_confirmation=true anywhere before actions, halt incremental dispatch
        let compact_check = self.buffer.replace([' ', '\n', '\r', '\t'], "");
        if compact_check.contains("\"needs_confirmation\":true") {
            self.halted_for_confirmation = true;
            return Vec::new();
        }

        if self.actions_array_start.is_none()
            && let Some(pos) = self.buffer.find("\"actions\"")
        {
            let after = &self.buffer[pos + 9..];
            if let Some(bracket_rel) = after.find('[') {
                let abs = pos + 9 + bracket_rel + 1;
                self.actions_array_start = Some(abs);
                self.scan_cursor = abs;
            }
        }

        let Some(_) = self.actions_array_start else {
            return Vec::new();
        };

        let mut emitted = Vec::new();
        let bytes = self.buffer.as_bytes();
        let mut i = self.scan_cursor;

        while i < bytes.len() {
            let b = bytes[i];
            if b == b']' {
                self.scan_cursor = i + 1;
                break;
            }
            if b != b'{' {
                i += 1;
                continue;
            }
            // Scan one balanced `{ ... }` action object
            let mut depth = 0usize;
            let mut in_str = false;
            let mut escaped = false;
            let mut j = i;
            let mut completed_end = None;
            while j < bytes.len() {
                let ch = bytes[j];
                if in_str {
                    if escaped {
                        escaped = false;
                    } else if ch == b'\\' {
                        escaped = true;
                    } else if ch == b'"' {
                        in_str = false;
                    }
                } else {
                    match ch {
                        b'"' => in_str = true,
                        b'{' => depth += 1,
                        b'}' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                completed_end = Some(j);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                j += 1;
            }

            if let Some(end_idx) = completed_end {
                let slice = &self.buffer[i..=end_idx];
                if let Ok(action) = serde_json::from_str::<DesktopAction>(slice) {
                    emitted.push(action);
                }
                i = end_idx + 1;
                self.scan_cursor = i;
            } else {
                // Incomplete object — wait for more stream chunks
                self.scan_cursor = i;
                break;
            }
        }

        emitted
    }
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

    #[test]
    fn streaming_action_extractor_yields_actions_incrementally_across_chunks() {
        let mut ext = StreamingActionExtractor::new();
        let c1 = r#"{"thought":"abrindo","needs_confirmation":false,"actions":[{"type":"launch_app","query":"Not"#;
        let c2 = r#"epad"},{"type":"wait","ms":300},{"type":"annotate_label","x":10,"y":20,"text":"Aqui"}]}"#;

        let out1 = ext.push_chunk(c1);
        assert!(out1.is_empty(), "incomplete action object must wait");
        let out2 = ext.push_chunk(c2);
        assert_eq!(out2.len(), 3);
        assert!(matches!(out2[0], DesktopAction::LaunchApp { .. }));
        assert!(matches!(out2[1], DesktopAction::Wait { ms: 300 }));
        assert!(matches!(out2[2], DesktopAction::AnnotateLabel { .. }));
    }

    #[test]
    fn streaming_action_extractor_halts_when_confirmation_required() {
        let mut ext = StreamingActionExtractor::new();
        let chunk = r#"{"thought":"fechar","needs_confirmation":true,"actions":[{"type":"hotkey","keys":["alt","f4"]}]}"#;
        let out = ext.push_chunk(chunk);
        assert!(out.is_empty(), "must halt streaming when needs_confirmation is true");
    }
}
