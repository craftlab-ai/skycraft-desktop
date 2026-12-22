# Registro Oficial de Erros, Bugs e Correções — Skycraft

Histórico técnico de todos os erros encontrados durante o desenvolvimento e auditorias do **Skycraft Desktop (100% Rust)**, com causa raiz, arquivos afetados e solução definitiva.

---

## v0.1.1 — Auditoria Pós-Freefall (6 Bugs Corrigidos)

| ID | Severidade | Bug / Sintoma | Causa Raiz | Arquivos | Correção Aplicada |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **BUG-012** | **Crítico** | Dupla transcrição atropelando tarefa já em execução | Um `MicUtterance::Early` já enfileirado no Whisper podia disparar `VoiceTranscript` depois que a bolinha entrou em `Thinking`/`Acting`, sobrescrevendo `active_run_id`. | `src/ui.rs` | Ignora `AgentEvent::VoiceTranscript` se `self.is_busy()` for `true`. |
| **BUG-011** | **Alto** | Mouse gamer/óptico (500–1000 Hz) cancelando o agente por vibração mínima | `WH_MOUSE_LL` disparava `trigger_kill()` com apenas 3 eventos `WM_MOUSEMOVE` em 250ms (3ms de jitter de 1 pixel). | `src/win_hooks.rs` | Exige deslocamento real `dx + dy >= 25 px` a partir do ponto âncora na janela de 250ms. |
| **BUG-010** | **Alto** | Duplo clique ignorado em apps Electron/Chrome | Os 5 eventos `SendInput` iam juntos com `0 ms` entre o 1º e o 2º clique; além disso `agent.rs` não rechecava `is_killed()` antes da verificação visual `256×160`. | `src/win_hooks.rs`, `src/agent.rs` | Pausa de `35 ms` entre o 1º e o 2º clique + checagem de `guard.is_killed()` antes do `did_mutate`. |
| **BUG-009** | **Médio** | `ui_click` / `ui_type` falhando com rótulos longos | Match exigia igualdade exata (`==`), falhando se o botão fosse `"Salvar alterações (Ctrl+S)"` e a IA pedisse `"Salvar"`. | `src/ui_tree.rs` | Passada 1 tenta match exato; Passada 2 faz fallback para `contains` (`len >= 3`, sempre bloqueando `is_password`). |
| **BUG-008** | **Médio** | Possível vazamento de 1–2 px na borda da tarja preta de senha | Arredondamento de escala no resize JPEG sem margem extra. | `src/capture.rs` | Adicionado padding de segurança `+6 px` em cada lado de `password_rects`. |
| **BUG-007** | **Baixo** | `confirm_shown_at` não limpo ao abortar confirmação | `abort_everything` limpava `pending_confirm`, mas mantinha o `Instant` anterior. | `src/ui.rs` | Adicionado `self.confirm_shown_at = None` em `abort_everything`. |

---

## v0.1.0 — Auditorias Iniciais (6 Bugs Corrigidos)

| ID | Severidade | Bug / Sintoma | Causa Raiz | Arquivos | Correção Aplicada |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **BUG-006** | **Crítico** | Whisper repetindo `"T T T T T T T..."` infinitamente | (1) Silêncio preenchido com `0.0` *depois* do `pcm_to_mel` (virava ruído no espaço log-mel); (2) `decoder.forward` no `candle` recebia só o último token em vez da sequência completa `&tokens`. | `src/voice/whisper.rs` | Padding de silêncio no PCM *antes* de `pcm_to_mel`, passagem completa de `&tokens` + trava anti-repetição e filtro de ruído. |
| **BUG-005** | **Crítico** | Eco infinito: a bolinha ouvia a própria voz da *Microsoft Maria* | `set_listening_state()` religava o microfone imediatamente após enfileirar o TTS assíncrono. | `src/voice/speaker.rs`, `src/voice/mic.rs`, `src/ui.rs` | Flag compartilhada `tts_speaking` ativa durante toda a fala + margem de `380–400 ms` de eco; microfone ignora áudio nesse período. |
| **BUG-004** | **Crítico** | Race condition ao cancelar turno do `agy.exe` | Cancelar não liberava o `Mutex` da sessão `agy` e eventos atrasados da task antiga corrompiam a UI. | `src/providers/antigravity.rs`, `src/agent.rs`, `src/ui.rs` | `run_id` por tarefa + `tokio::select!` com kill imediato do processo `agy` interrompido. |
| **BUG-003** | **Crítico** | Processo zumbi `agy.exe` ficando aberto ao fechar o app | `AGY_SESSION` em `static OnceLock` não tinha `kill_on_drop(true)` nem cleanup no fechamento. | `src/providers/antigravity.rs`, `src/ui.rs` | `cmd.kill_on_drop(true)` + `shutdown_session()` e remoção de `skycraft_frame.jpg` no `eframe::App::on_exit`. |
| **BUG-002** | **Alto** | Primeira sílaba cortada na transcrição (*"Abre"* → *"bre"*) | `speech_buf` só começava a gravar *após* o RMS cruzar o limiar do VAD. | `src/voice/mic.rs` | Buffer circular de pré-gravação (*pre-roll* de `300 ms`) colado no início de toda fala. |
| **BUG-001** | **Alto** | Crash do Codex no modo conversa rápida + foco preso na janela `Skycraft` | `codex exec -i` falhava quando ainda não existia screenshot; `get_focused_element()` lia a própria bolinha. | `src/providers/codex.rs`, `src/ui_tree.rs` | `-i` só enviado se `image_path.exists()`; `ui_tree` ignora `"Skycraft"` e seleciona a janela real atrás dela. |
