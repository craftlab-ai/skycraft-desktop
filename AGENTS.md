# AGENTS.md — Skycraft Desktop

## Resumo
Agente desktop de voz e controle de computador **100% em Rust** para Windows (`egui` bolinha flutuante 60 FPS), combinando o **Modo Antigravity Completo** (navegador autônomo, skills, MCPs e Gemini), assinaturas locais (`Claude`, `Codex`, `Gemini`) e controle nativo Win32 (`UI Automation` + `SendInput` + `EVENT_TAG`).

## Stack
- **Linguagem / UI:** Rust (edition 2024), `eframe`/`egui` 0.31 (janela transparente *always-on-top*), `tokio`.
- **Voz Local (\$0):** `cpal` (WASAPI + VAD + *Noise Escape* + *EarlyTranscriber*), `candle` (`openai/whisper-tiny` pt-BR), `edge-tts` + Win32 MCI (`mciSendStringW`) + fallback offline `tts` (SAPI).
- **Windows Nativo:** `xcap` (tela + grade `256×160`), `uiautomation` (`InvokePattern`/`ValuePattern` + `IsPassword`), `windows-sys` (`WH_MOUSE_LL`/`WH_KEYBOARD_LL` com `EVENT_TAG`), `enigo`, `global-hotkey`.

## Regras Obrigatórias (Anti-Regressão)
- **Idioma:** Todo texto de UI, logs, prompts e respostas faladas em **Português do Brasil**.
- **Zero segredos ou API keys:** Toda autenticação de IA delega exclusivamente aos CLIs oficiais (`agy`, `claude`, `codex`, `gemini`). Nunca salvar tokens/senhas no código ou no repo.
- **Privacidade Fail-Closed:** Sempre inspecionar `ui_tree` antes do screenshot para pintar tarja preta (`+6 px`) sobre campos `IsPassword`; nunca expor valor de senha.
- **Win32 & Concorrência:**
  - Nunca chamar `mciSendStringW` fora da thread dona do alias `skytts` (thread-affinity do Win32 MCI).
  - Nunca usar `cmd.status()` bloqueante na thread de áudio ou segurar `Mutex` durante `spawn()` de CLI.
  - Todo subprocesso CLI deve usar `CREATE_NO_WINDOW`, `kill_on_drop(true)`, timeout e cancelamento via `tokio::select!`.
  - Toda coordenada de mouse deve ser validada contra `win_hooks::virtual_screen_bounds()` (multi-monitor).
- **Merges Pequenos e Atômicos (Small PRs / Entrega Incremental):** Cada branch, PR ou merge deve resolver **apenas 1 problema ou fatia funcional** (proibido *Big Bang Merge*, *Mega-PR* ou misturar feature + refatoração + bugfix). Alvo: ≤ 3–5 arquivos de código e ≤ 200–300 linhas; acima de ~400 linhas ou > 6 arquivos, fatiar antes em merges sequenciais menores e independentes (detalhes em `.agents/rules/small-merges.md`).
- **Whisper (`candle`):** Sempre preencher silêncio no PCM *antes* de `pcm_to_mel` e passar `&tokens` completo em `decoder.forward`.

## Comandos de Verificação (Obrigatório antes de concluir)
- Guardrail completo (scan anti-segredos + `cargo test` + `clippy` + build release): `powershell -ExecutionPolicy Bypass -File .\scripts\verify.ps1`
- Guardrail rápido (usado no `pre-commit`): `powershell -ExecutionPolicy Bypass -File .\scripts\verify.ps1 -Quick`
- Testes unitários: `cargo test`
- Lint estrito: `cargo clippy --all-targets -- -D warnings`
- Build final: `cargo build --release`
- Rodar: `.\target\release\skycraft.exe`

## Mapa de Documentos & Harness
- Escopo e regras de negócio: `PRD.md`
- Andamento e decisões: `STATUS.md`
- Histórico de bugs e correções: `docs/BUGS_E_CORRECOES.md`
- Roadmap técnico: `docs/ROADMAP_E_CRITICOS.md` e `docs/ANALISE_FREEFALL_VS_SKYCRAFT.md`
- Regras modulares: `.agents/rules/small-merges.md`, `.agents/rules/win32-audio.md` e `.agents/rules/privacy-safety.md`
- Guardrails mecânicos: `.agents/hooks.json`, `scripts/hook_guard.ps1`, `.githooks/pre-commit` e `.github/workflows/ci.yml`
- Skill local de release: `.agents/skills/release-skycraft/SKILL.md`
- Ao encerrar qualquer entrega ou bugfix, atualize `STATUS.md` e `docs/BUGS_E_CORRECOES.md`.
