# PRD — Skycraft Desktop

## Objetivo
Entregar um assistente desktop nativo para Windows em formato de **bolinha flutuante transparente movida por voz** (estilo OpenAI Sky / Freefall), usando diretamente as **assinaturas de IA já existentes do usuário** (Antigravity, Claude, Codex, Gemini) sem exigir API keys pagas por token.

## Escopo (Entregue até v0.2.1)
- [x] Bolinha flutuante transparente 60 FPS em Rust (`egui`), arrastável, sem console.
- [x] Captura de voz contínua (WASAPI) com *pre-roll* 300ms, *Noise Escape* e *EarlyTranscriber* (250ms).
- [x] Transcrição local offline pt-BR com Whisper em Rust puro (`candle`).
- [x] Vozes neurais naturais pt-BR (*Francisca*, *Antônio*, *Thalita*) com fallback offline (*Microsoft Maria*) e trava anti-eco.
- [x] Modo Antigravity Completo (`agy stream-json` persistente com navegador autônomo, skills, MCPs, verificação `agy usage`, botão `agy login` e seletor de modelos).
- [x] Provedores alternativos por assinatura (`Claude`, `Codex`, `Gemini`).
- [x] Roteador instantâneo local (`< 5 ms`) para horas, apps comuns, mídia e stop-words.
- [x] Controle nativo Windows (`UI Automation` sem mouse + `SendInput` marcado com `EVENT_TAG`, verificação `256×160`, multi-monitor e confirmação âmbar 500ms).

## Próximas Fases (Backlog)
- [ ] VAD neural local (Silero ONNX) + `melfilters.bytes` oficial da OpenAI.
- [ ] Modo Servidor MCP no próprio `skycraft.exe`.
- [ ] System Tray (bandeja do Windows) + opção de iniciar com o Windows.
- [ ] Set-of-Marks (SoM) visual para apps Web/Electron sem árvore UIA completa.

## Fora de Escopo (Agora)
- Cobrança/uso de API keys pagas por token como requisito obrigatório.
- Runtimes pesados de UI (Electron / Chromium embarcado / Node em runtime).
- Bypass de autenticação, scraping de cookies privados ou automação de CAPTCHAs.

## Regras de Negócio (Segurança & Privacidade)
1. **Interrupção soberana do humano:** Mexer o mouse (`>= 25 px`), pressionar tecla física ou acionar `Alt+Esc` / `Ctrl+Shift+Esc` / duplo `Esc` interrompe voz e ações imediatamente.
2. **Privacidade Fail-Closed:** Janelas de bancos/cofres de senha bloqueiam captura; campos `IsPassword` recebem tarja preta (`+6 px`) antes do JPEG.
3. **Confirmação à prova de acidente:** Ações destrutivas (`Alt+F4`, `Delete`, `Ctrl+W`, `UiClick` em *Excluir/Enviar/Pagar*) exigem aprovação explícita após *settle* de `500 ms`.
