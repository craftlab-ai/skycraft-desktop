# Skycraft — Melhorias, Arquitetura e Itens Críticos

Documento vivo do projeto **Skycraft** (agente desktop 100% Rust + `egui`, estilo OpenAI Sky / Freefall, usando suas assinaturas existentes sem API key paga).

---

## 1. O que já está implementado e validado

### Camada Nativa Windows (100% Rust)
- **Bolinha flutuante transparente 60 FPS (`src/ui.rs`, `src/main.rs`)**: sem bordas, *always-on-top*, reage ao volume real do microfone, arrastável, menu com clique direito.
- **Captura de tela + Windows UI Automation (`src/capture.rs`, `src/ui_tree.rs`)**: captura nativa via `xcap` + leitura de botões/campos exatos da janela ativa ignorando a própria janela do `Skycraft`.
- **Controle nativo (`src/control.rs`)**: cliques, duplo clique, clique direito, digitação, atalhos e scroll via `enigo` (`SendInput`).

### Motor de Voz Local (\$0 em API)
- **Microfone contínuo + VAD adaptativo (`src/voice/mic.rs`)**: ajusta o piso de ruído ambiente dinamicamente via `cpal` (WASAPI).
- **Whisper local em Rust puro (`src/voice/whisper.rs`)**: `openai/whisper-base` via `candle` em português (`pt-BR`) com decoder completo + trava anti-repetição.
- **Voz de resposta + Trava Anti-Eco (`src/voice/speaker.rs`)**: *Microsoft Maria (`pt-BR`)* com trava `tts_speaking` (+400ms de margem) para a bolinha nunca ouvir a própria voz e parada imediata (*barge-in*).

### Integração por Assinatura (Estilo Orca.dev)
- **Antigravity / Gemini Hydrogen Medium (`src/providers/antigravity.rs`)**: sessão persistente `agy.exe --input-format stream-json --output-format stream-json` (~1.5s por turno após inicialização) + reconexão automática.
- **Claude Code (`src/providers/claude.rs`)**, **OpenAI Codex (`src/providers/codex.rs`)**, **Gemini CLI (`src/providers/gemini.rs`)**.

---

## 2. Melhorias Críticas Inspiradas no Freefall (Aplicadas Agora)

| # | Melhoria | Problema que resolve | Onde fica |
| :--- | :--- | :--- | :--- |
| **1** | **Fila de Múltiplas Ações em 1 Turno (`actions: [...]`)** | Evita gastar 4 chamadas de IA para tarefas simples (ex: `Win+R` → `notepad` → Enter → digitar texto). Fica **4x–5x mais rápido**. | `src/control.rs`, `src/providers/mod.rs`, `src/agent.rs` |
| **2** | **Modo Conversa Rápida sem Print** | Perguntas e cumprimentos pulam `xcap` + `uiautomation` e vão direto para a sessão quente do `agy` (~1.5s). | `src/agent.rs`, `src/providers/mod.rs` |
| **3** | **Confirmação Obrigatória em Ações de Risco** | Bloqueia ações destrutivas (`Alt+F4`, `Delete`, `Ctrl+W` ou flag `needs_confirmation` da IA) e muda a bolinha para **âmbar (`Confirmar?`)**, exigindo clique/confirmação antes de executar. | `src/safety.rs`, `src/agent.rs`, `src/ui.rs` |
| **4** | **Interrupção Instantânea (TTS + Automação)** | `Alt+Esc` (global), `Ctrl+Shift+Esc` (global), duplo `Esc` na bolinha ou clique durante execução calam a voz na hora e abortam a fila de ações. | `src/voice/speaker.rs`, `src/main.rs`, `src/ui.rs` |

---

## 3. Evoluções Críticas — Paridade OpenAI Sky/Skydive & Freefall (Issues `#10`–`#21`)

- [x] **Modo Guia com Anotações na Tela (`#10`)** — `src/screen_overlay.rs`: `AnnotateBox`, `AnnotateArrow`, `AnnotateLabel` e `ClearAnnotations` em overlay Win32 *click-through* (`WDA_EXCLUDEFROMCAPTURE`).
- [x] **Entrada Híbrida Voz + Texto — Quick Command Bar (`#11`)** — `src/ui.rs`, `src/main.rs`: barra retrátil via `Alt+Shift+Space` / menu / bandeja, integrada a comandos instantâneos e *Mid-Task Steering*.
- [x] **System Tray + Iniciar com o Windows (`#12`)** — `src/tray.rs`: ícone nativo `Shell_NotifyIconW` na bandeja do relógio + toggle `HKCU\...\Run`.
- [x] **Mid-Task Steering + Voice Barge-in (`#13`)** — `src/agent.rs` (`SteeringQueue`), `src/voice/mic.rs`, `src/ui.rs`: modo fone de ouvido para interromper (`"para"`) ou redirecionar tarefas ao vivo sem perder contexto.
- [x] **VAD Espectral de Banda Vocal + `melfilters.bytes` oficial (`#14`)** — `src/voice/mic.rs` (classificador Goertzel 300–3400 Hz + ZCR) e `src/voice/whisper.rs` (`load_official_mel_filters` / `parse_mel_filters_bytes` 80 e 128 bandas com fallback Slaney exato).
- [x] **Ring Buffer Contínuo de Tela *Change-Gated* (`#15`)** — `src/capture.rs` (`ScreenRingBuffer`): captura incremental estritamente *fail-closed* em background com resumo temporal e cache `< 1 ms` no passo 1.
- [x] **Execução Incremental de Ações em Streaming (`#16`)** — `src/providers/mod.rs` (`StreamingActionExtractor`) + `src/providers/antigravity.rs`: despacha ações seguras conforme chegam no stream, pausando em risco ou `needs_confirmation`.
- [x] **Modo Servidor MCP no próprio `skycraft.exe` (`#17`)** — `src/mcp.rs` + `skycraft mcp` em `src/main.rs`: servidor JSON-RPC 2.0 sobre `stdio` expondo 6 ferramentas seguras.
- [x] **Visão Set-of-Marks (SoM) para Apps Web/Electron (`#18`)** — `src/som.rs` + `src/capture.rs`: badges `[1]..[N]` desenhados apenas no JPEG mascarado (pulando campos `IsPassword`) e ação `SomClick` validada pelo `SafetyGuard`.
- [x] **Modelos 100% Locais / OpenAI-Compatible (`#19`)** — `src/providers/ollama.rs`: suporte a Ollama (`/api/chat`) e LM Studio (`/v1/chat/completions`) sem custo de API.
- [x] **Arquitetura Dividida *Fast Model + Planner* (`#20`)** — `src/providers/antigravity.rs` (`select_model_for_turn`): `HydrogenLow` para conversa/triagem, `HydrogenMedium` para visão e escalonamento automático para `NeonMedium` em tarefas longas ou sem mudança visual.
- [x] **Comandos Contextuais Instantâneos (`#21`)** — `src/fast_commands.rs`: trava `BROWSER_ONLY` por executável em foco (`win_hooks::foreground_process_name`) e replay `"de novo"` / `"desce mais"` / `"sobe mais"` (TTL 15 s).

---

## 4. Bugs Corrigidos na Auditoria de Estabilidade

- [x] **Race condition ao cancelar no meio da resposta (`antigravity.rs`, `agent.rs`, `ui.rs`)**: Adicionado `run_id` por tarefa + `tokio::select!` no `agy` para cancelar instantaneamente e ignorar eventos obsoletos.
- [x] **Processo zumbi `agy.exe` ao sair (`antigravity.rs`, `ui.rs`)**: Adicionado `kill_on_drop(true)` + `shutdown_session()` no `on_exit` do `eframe` + limpeza de `%TEMP%\skycraft_frame.jpg`.
- [x] **Primeira sílaba cortada no microfone (`mic.rs`)**: Adicionado buffer circular de pré-gravação (*pre-roll* de 300ms) antes do disparo do VAD.
- [x] **Crash do Codex no modo conversa sem screenshot (`codex.rs`)**: Só passa `-i <imagem>` quando o arquivo realmente existe.
- [x] **Voz continuando ao confirmar ação crítica (`ui.rs`)**: `speaker.stop()` chamado imediatamente ao clicar para confirmar.

---

## 5. Otimizações de Baixa Latência (Sem API Paga)

- [x] **Pré-aquecimento do `agy.exe` na abertura + `gemini-4-hydrogen-low`** (`antigravity.rs`, `ui.rs`): sessão já inicia quente junto com a bolinha e responde com menos latência de *thinking*.
- [x] **Roteador Instantâneo Local em Rust (`< 5 ms`)** (`fast_commands.rs`, `agent.rs`): horas, data, abrir apps (Bloco de Notas, Calculadora, Chrome, Edge, Explorador, Terminal, YouTube, WhatsApp), volume, mídia e atalhos (`Win+D`, copiar/colar/desfazer) executam sem chamar a IA.
- [x] **Whisper Tiny + VAD de `550 ms`** (`whisper.rs`, `mic.rs`): transcrição 2x–3x mais rápida na CPU e resposta quase imediata ao terminar de falar.
