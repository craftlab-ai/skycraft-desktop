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
- **Auditoria ao Vivo (`BUG-031` a `BUG-036`)** — trava de instância única Win32 (`CreateMutexW`), pós-verificação `capture_luma_grid_only()` sem gravar frame sem máscara, liberação do `Mutex` durante `spawn()` do `agy.exe`, trava síncrona `tts_speaking`, roteamento sem falso-positivo (*chocolate*/*password*) e parser de `agy usage` (16 testes unitários passando).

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
