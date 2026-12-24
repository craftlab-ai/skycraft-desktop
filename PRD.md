# PRD — Skycraft Desktop

## Objetivo
Entregar um assistente desktop nativo para Windows em formato de **bolinha flutuante transparente movida por voz** (estilo OpenAI Sky / Freefall), usando diretamente as **assinaturas de IA já existentes do usuário** (Antigravity, Claude, Codex, Gemini) sem exigir API keys pagas por token.

## Escopo (Entregue até v0.2.1 + Paridade Sky/Freefall)
- [x] Bolinha flutuante transparente 60 FPS em Rust (`egui`), arrastável, sem console.
- [x] Captura de voz contínua (WASAPI) com *pre-roll* 300ms, *Noise Escape*, *EarlyTranscriber* (250ms), VAD espectral de banda vocal (300–3400 Hz) e modo *Voice Barge-in* / *Mid-Task Steering* (fone de ouvido).
- [x] Transcrição local offline pt-BR com Whisper em Rust puro (`candle`) e suporte a tabela oficial `melfilters.bytes` (80/128 bandas) com fallback Slaney exato.
- [x] Vozes neurais naturais pt-BR (*Francisca*, *Antônio*, *Thalita*) com fallback offline (*Microsoft Maria*) e trava anti-eco.
- [x] Modo Antigravity Completo (`agy stream-json` persistente com navegador autônomo, skills, MCPs, verificação `agy usage`, botão `agy login`, seletor de modelos, Roteamento Duplo *Fast + Planner* e execução incremental em streaming).
- [x] Provedores alternativos por assinatura (`Claude`, `Codex`, `Gemini`) e provedor 100% local offline (`Ollama` / `LM Studio` OpenAI-compatible).
- [x] Entrada Híbrida Voz + Texto (*Quick Command Bar* via `Alt+Shift+Space` / menu / bandeja).
- [x] Roteador instantâneo local (`< 5 ms`) com índice dinâmico de apps, atalhos contextuais `BROWSER_ONLY` e memória curta de repetição (`"de novo"` / `"desce mais"`, TTL 15 s).
- [x] Controle nativo Windows (`UI Automation` sem mouse + `SendInput` marcado com `EVENT_TAG`, cursor visual híbrido, verificação `256×160`, multi-monitor e confirmação âmbar 500ms).
- [x] Modo Guia com Anotações na Tela (`AnnotateBox`, `AnnotateArrow`, `AnnotateLabel`, `ClearAnnotations` click-through e excluídas de screenshots via `WDA_EXCLUDEFROMCAPTURE`).
- [x] Visão *Set-of-Marks* (SoM) automática em apps Web/Electron (`[1]..[N]` no frame mascarado, respeitando `IsPassword` e `SafetyGuard`).
- [x] Ring Buffer contínuo de tela (*change-gated*, estritamente *fail-closed*) com reuso de frame fresco em `< 1 ms`.
- [x] Modo Servidor MCP nativo (`skycraft mcp` via `stdio`, JSON-RPC 2.0, 6 ferramentas seguras).
- [x] System Tray nativo do Windows (`Shell_NotifyIconW`) + opção *Iniciar com o Windows* (`HKCU\...\Run`).

## Próximas Fases (Backlog)
- [ ] Empacotar opcionalmente modelo neural `silero_vad.onnx` embutido para ambientes de ruído extremo.
- [ ] Streaming multimodal nativo áudio/vídeo caso CLIs oficiais passem a expor canal bidirecional em tempo real.

## Fora de Escopo (Agora)
- Cobrança/uso de API keys pagas por token como requisito obrigatório.
- Runtimes pesados de UI (Electron / Chromium embarcado / Node em runtime).
- Bypass de autenticação, scraping de cookies privados ou automação de CAPTCHAs.

## Regras de Negócio (Segurança & Privacidade)
1. **Interrupção soberana do humano:** Mexer o mouse (`>= 25 px`), pressionar tecla física ou acionar `Alt+Esc` / `Ctrl+Shift+Esc` / duplo `Esc` interrompe voz e ações imediatamente.
2. **Privacidade Fail-Closed:** Janelas de bancos/cofres de senha bloqueiam captura; campos `IsPassword` recebem tarja preta (`+6 px`) antes do JPEG.
3. **Confirmação à prova de acidente:** Ações destrutivas (`Alt+F4`, `Delete`, `Ctrl+W`, `UiClick` em *Excluir/Enviar/Pagar*) exigem aprovação explícita após *settle* de `500 ms`.
