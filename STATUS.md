# STATUS — Skycraft Desktop

**Versão atual:** `v0.2.1` | **Repositório:** `https://github.com/craftlab-ai/skycraft-desktop`

## Feito
- `v0.1.0` — Bolinha flutuante 100% Rust (`egui`), voz local pt-BR (`cpal` + `candle` Whisper + TTS), assinaturas (`Antigravity`, `Claude`, `Codex`, `Gemini`), roteador `< 5 ms`, hooks Win32 `EVENT_TAG`, grade `256×160`, tarja preta `IsPassword`, `InvokePattern`/`ValuePattern`.
- `v0.1.1` — 6 bugfixes pós-Freefall (`BUG-007` a `BUG-012`) + criação de `docs/BUGS_E_CORRECOES.md`.
- `v0.1.2` — 6 bugfixes de concorrência, multi-monitor e ciclo n-gram no Whisper (`BUG-013` a `BUG-018`).
- `v0.1.3` — 6 bugfixes de parser JSON, timeout/cancelamento nos CLIs e trava em `UiClick` sensível (`BUG-019` a `BUG-024`), 0 warnings no `clippy -D warnings`.
- `v0.2.0` — Modo Antigravity Completo (navegador autônomo + skills + MCPs + seletor de modelos + `agy usage`/`agy login`) e vozes neurais naturais pt-BR (*Francisca*, *Antônio*, *Thalita*).
- `v0.2.1` — 6 bugfixes no motor de voz neural e seletor Antigravity (`BUG-025` a `BUG-030`) + aplicação do **Marlon Harness Forge (Nível 2 — Blindar)**.
- **Harness Engineering Completo** — 14 testes unitários anti-regressão (`cargo test` integrado ao `scripts/verify.ps1`), hooks mecânicos (`.agents/hooks.json` + `scripts/hook_guard.ps1` + `.githooks/pre-commit`), regras modulares (`.agents/rules/win32-audio.md`, `.agents/rules/privacy-safety.md`) e CI Windows no GitHub Actions (`.github/workflows/ci.yml`).
- **Auditoria ao Vivo (`BUG-031` a `BUG-036`)** — trava de instância única Win32 (`CreateMutexW`), pós-verificação `capture_luma_grid_only()` sem gravar frame sem máscara, liberação do `Mutex` durante `spawn()` do `agy.exe`, trava síncrona `tts_speaking`, roteamento sem falso-positivo (*chocolate*/*password*) e parser de `agy usage`.
- **Varredura Completa (`BUG-037` a `BUG-049`, Issues `#1`–`#7`) + Cursor Visual Híbrido (Issue `#8`)** — correção do travamento em `OrbState::Transcribing`, privacidade fail-closed profunda em UIA + multi-monitor, cancelamento por geração em `SafetyGuard` com `Notify`, filtro `HotKeyState::Pressed`, RAII `ActingGuard` + `Enigo` com `EVENT_TAG`, âncora de mouse no hook, segurança expandida em `safety.rs`, kill de árvore de processos `.cmd` nos CLIs, `VoiceSpeaker` por `epoch` + `pending_speaks`, cap rígido no VAD, e **setinha própria overlay (`UpdateLayeredWindow` + `WDA_EXCLUDEFROMCAPTURE`) + movimento suave do cursor real com `EVENT_TAG`**.
- **Roteamento Híbrido Neuro-Simbólico & Índice Dinâmico de Apps (`src/app_index.rs`)** — descoberta automática em background (Menu Iniciar `.lnk`, Área de Trabalho, Registro `App Paths` e Microsoft Store/UWP `Get-StartApps`), busca fuzzy (Jaro-Winkler + Damerau-Levenshtein + fonética PT-BR), ranking por *Frecency* (`%LOCALAPPDATA%\skycraft\app_index.json`), apelidos treináveis por voz (`aliases.json`), foco inteligente de janelas abertas (`EnumWindows` + `SetForegroundWindow`, fail-closed para janelas sensíveis), pré-abertura especulativa em comandos compostos e primitivas OS `launch_app`/`focus_window` em `control.rs` (31 testes unitários passando).

## Próximos Passos
- [ ] Testar fluxo completo por voz na `v0.2.1` (navegação web via Antigravity + apps locais Windows).
- [ ] Avaliar implementação de System Tray + iniciar com o Windows.
- [ ] Avaliar VAD neural Silero (ONNX) para ambientes ruidosos.
- [ ] Expor `skycraft.exe` como servidor MCP local.

## Decisões Tomadas
- **2026-12-22:** Adotado Rust 100% puro com `egui` (em vez de Tauri/Electron) para binário único leve (~20–30 MB RAM) e latência mínima Win32.
- **2026-12-22:** Adotado `agy.exe --input-format stream-json --output-format stream-json` persistente para reaproveitar a assinatura Antigravity com acesso total ao navegador autônomo e skills.
- **2026-12-22:** Adotado `edge-tts` + Win32 MCI (`mciSendStringW`) com fallback SAPI (*Maria Offline*) para vozes neurais naturais sem custo de API.
- **2026-12-22:** Criado repositório `craftlab-ai/skycraft-desktop` para preservar histórico existente em `craftlab-ai/skycraft`.
- **2026-12-24:** Adotado modo híbrido de cursor visual (`src/cursor_overlay.rs` via Win32 `UpdateLayeredWindow` `264×132` com `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` e `WDA_EXCLUDEFROMCAPTURE`): cursor real desliza suavemente com crachá `"Skycraft"` + onda de clique nas ações de mouse, enquanto a setinha própria do Skycraft desliza em `UiClick`/`UiType` mantendo o mouse do usuário livre.
- **2026-12-24:** Adotado **Fast-Path Determinístico com Indexação Local, Fuzzy Matching (Jaro-Winkler + Damerau-Levenshtein + fonética PT-BR) e Frecency** (`src/app_index.rs`) + primitivas OS `launch_app`/`focus_window`, eliminando dependência de lista hardcoded e ciclos de screenshot+LLM para abrir ou alternar entre aplicativos do notebook.
