# Registro Oficial de Erros, Bugs e Correções — Skycraft

Histórico técnico de todos os erros encontrados durante o desenvolvimento e auditorias do **Skycraft Desktop (100% Rust)**, com causa raiz, arquivos afetados e solução definitiva.

---

## v0.2.2 (em progresso) — Varredura Completa + Cursor Visual Híbrido (19 Bugs Corrigidos)

| ID | Severidade | Bug / Sintoma | Causa Raiz | Arquivos | Correção Aplicada |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **BUG-049** | **Baixo** | `scripts/verify.ps1` retornava exit code `1` no PowerShell 5.1 mesmo com `VERIFY_OK` | `cargo clippy ... 2>&1` em PS 5.1 convertia stderr informativo (`Finished...`) em `NativeCommandError`. | `scripts/verify.ps1` | Execução via `cmd /c "... 2>&1"` checando `$LASTEXITCODE` real de `test`, `clippy` e `build`. |
| **BUG-048** | **Médio** | `fast_commands.rs` ignorava erros de `execute_action` e dava falso positivo em *"mutação"* | Uso de `let _ = control::execute_action(...)` e `lower.contains("muta")`. | `src/fast_commands.rs` | Helper `run_instant_hotkey` propagando erro + matching por palavra exata `has_word` (+ teste unitário). |
| **BUG-047** | **Médio** | `Hotkey` descartava teclas desconhecidas e `SendInput` ignorava bloqueio UIPI | `filter_map(parse_key)` ignorava teclas inválidas e `SendInput` descartava retorno `0`. | `src/control.rs`, `src/win_hooks.rs` | `parse_hotkey_list` falha explicitamente em tecla inválida (+ teste); `send_tagged_*` validam contagem de `SendInput`. |
| **BUG-046** | **Alto** | VAD travava e crescia `speech_buf` sem limite sob ruído contínuo + `mic_level` congelava ao desconectar | `max_speech_dur` (15s) só rodava no ramo abaixo do threshold; error callback não zerava `mic_level_bits`. | `src/voice/mic.rs` | Cap rígido de tempo/amostras e escape de ruído estacionário também no ramo ativo (+ teste) e zero em erro WASAPI. |
| **BUG-045** | **Alto** | `VoiceSpeaker::stop()` não cancelava fila, furo no anti-eco entre falas, timeout SAPI 20s e MP3 fixo | `Speak` na fila resetava `interrupt = false`; `tts_speaking = false` era gravado com fala pendente; SAPI saía sem `stop()`. | `src/voice/speaker.rs`, `src/ui.rs` | Cancelamento por `epoch: AtomicU64`, contador `pending_speaks` com `PendingSpeakGuard` (+ testes), timeout SAPI 35s com `stop()` e MP3 por PID limpo após uso. |
| **BUG-044** | **Alto** | `antigravity.rs` repetia tarefa inteira após timeout, travava 20s no boot e vazava processo no shutdown | Qualquer `Err` caía no retry; `spawn` não escutava cancelamento/EOF; `OnceLock` aceitava sessão após `on_exit`; `launch_login` sem wrapper. | `src/providers/antigravity.rs` | Retry restrito a `DeadTransport` de sessão aquecida, `select!` com `guard.cancelled()` no boot, flag `SHUTTING_DOWN` + `kill_process_tree` e `build_hidden_std_command`. |
| **BUG-043** | **Alto** | `stdin.write_all` fora do timeout/cancelamento, processos filhos `.cmd` zumbis e temp file fixo no Codex | `write_all` rodava antes do `select!`; `kill_on_drop` não matava netos `node.exe`; `skycraft_codex_out.txt` era fixo. | `src/providers/mod.rs`, `src/providers/codex.rs` | `stdin.write_all` dentro do `select!`/timeout, `kill_process_tree` via `taskkill /T /F` e temp file único com RAII drop no Codex. |
| **BUG-042** | **Alto** | `request_fast_chat` engolia erros e anexava screenshot obsoleto no Codex | `if let Ok(...)` ignorava erro/cancelamento e passava `skycraft_frame.jpg` como dummy path. | `src/agent.rs`, `src/providers/mod.rs`, `claude.rs`, `codex.rs`, `gemini.rs`, `antigravity.rs` | Tratamento explícito de `Err` em `request_fast_chat` e assinatura `image_path: Option<&Path>` (`None` no chat rápido). |
| **BUG-041** | **Alto** | Bypasses em `safety.rs` (`UiType`, `"Itaú"` com acento, comandos destrutivos) e sobrescrita de alerta em `agent.rs` | `UiType` caía em `_ => None`; sem normalização de acentos; `ai_confirm_prompt.or(detected_risk)` ocultava alertas do `SafetyGuard`. | `src/safety.rs`, `src/agent.rs` | Normalização pt-BR (`normalize_pt`), cobertura de `UiType`/padrões destrutivos/hotkeys e agregação obrigatória de todos os riscos do batch (+ testes). |
| **BUG-040** | **Alto** | Vazamento de `agent_acting = true`, Kill Switch desligado em `Enigo` e falso abort em `mouse_proc` | Retornos antecipados pulavam `store(false)`; `Enigo` sem `EVENT_TAG`; `mouse_proc` não atualizava âncora em eventos `EVENT_TAG`. | `src/control.rs`, `src/win_hooks.rs` | RAII `ActingGuard` (+ teste), `Enigo` com `windows_dw_extra_info: Some(EVENT_TAG)`, atualização de `anchor_x/y` em `EVENT_TAG` + `sync_mouse_anchor`. |
| **BUG-039** | **Alto** | Atalhos globais (`Alt+Space`, `Alt+Esc`) disparavam em duplicidade (`Pressed` + `Released`) | Loop de `GlobalHotKeyEvent` em `ui.rs` não filtrava `hk.state == HotKeyState::Pressed`. | `src/ui.rs` | Filtragem explícita por `HotKeyState::Pressed`. |
| **BUG-038** | **Crítico** | `SafetyGuard` compartilhado resetado antes da execução anterior encerrar | `trigger_voice_goal` chamava `guard.reset()` no mesmo `AtomicBool`, acordando runs antigas em paralelo. | `src/safety.rs`, `src/ui.rs`, `src/providers/*` | Cancelamento por geração monotônica (`start_new_run()`) + `tokio::sync::Notify` (`guard.cancelled()`) (+ teste unitário). |
| **BUG-037** | **Crítico** | Privacidade fail-open em erro de UIA, `.depth(6)` raso para senhas e offset multi-monitor | `agent.rs` continuava com `password_rects = []` em erro; `.depth(6)` não atingia `<input type="password">` em browsers; `ui_tree.rs` descartava coords `< 0`; `capture.rs` não subtraía origem do monitor. | `src/agent.rs`, `src/ui_tree.rs`, `src/capture.rs`, `src/win_hooks.rs` | Fail-closed total em `agent.rs`, varredura profunda nativa `TreeScope::Descendants` (`UIProperty::IsPassword`) + janelas visíveis Win32, coords via `virtual_screen_bounds` e subtração `(monitor.x, monitor.y)` em `capture.rs`. |
| **BUG-037-UI** | **Crítico** | Bolinha travava em `"Entendendo..."` e descartava comandos de voz `Final` | `OrbState::Transcribing` estava incluído em `is_busy()`, fazendo `VoiceTranscript` e `VoiceReady` serem ignorados; `Final` não checava `listening_voice`. | `src/ui.rs` | Separado `is_agent_busy()` de `OrbState::Transcribing` e checagem de `listening_voice` no ramo `MicUtterance::Final`. |
| **BUG-036** | **Baixo** | Status `agy usage` podia exibir cabeçalho/divisor de tabela | `check_auth_status` pegava cegamente a primeira linha não vazia. | `src/providers/antigravity.rs` | Criado `parse_agy_usage_summary` filtrando divisores e priorizando linhas de conta/cota/plano (+ teste unitário). |
| **BUG-035** | **Médio** | Palavras como *"chocolate"* ou *"password"* desligavam o Modo Antigravity | `needs_local_desktop_control` usava `.contains("cola")` / `.contains("word")`. | `src/agent.rs` | Matching por fronteira de palavra para gatilhos curtos + frases exatas (+ teste unitário). |
| **BUG-034** | **Médio** | Janela de corrida de eco ao reativar microfone antes do TTS iniciar | `VoiceSpeaker::speak` só enfileirava o comando; `tts_speaking` era ativado depois na thread de áudio. | `src/voice/speaker.rs` | `tts_speaking.store(true)` síncrono dentro de `speak()` antes de enviar ao canal. |
| **BUG-033** | **Alto** | `AGY_SESSION` Mutex travava durante `spawn()` e retry do `agy.exe` | `invoke_with_timeout` mantinha `session_guard` preso ao reiniciar `agy.exe`, impedindo `shutdown_session` (500 ms). | `src/providers/antigravity.rs` | Sessão retirada do `Mutex` antes de `spawn()`/`send_turn()` e checagem de `guard.is_killed()` antes do retry. |
| **BUG-032** | **Alto** | Pós-verificação sobrescrevia `skycraft_frame.jpg` SEM tarja preta de senha | `agent.rs` chamava `capture_primary_screen(&[])` após ações. | `src/capture.rs`, `src/agent.rs` | Criado `capture_luma_grid_only()` 100% em memória (nunca grava JPEG sem máscara no disco). |
| **BUG-031** | **Crítico** | Duas instâncias simultâneas de `skycraft.exe` disputavam microfone, MCI `skytts` e hotkeys | Falta de trava de instância única no `main.rs`. | `Cargo.toml`, `src/main.rs` | `SingleInstanceGuard` com Win32 Named Mutex (`Local\SkycraftDesktopSingleInstance`) fechando duplicatas na hora. |

---

## v0.2.1 — Auditoria do Motor de Voz Neural e Seletor Antigravity (6 Bugs Corrigidos)

| ID | Severidade | Bug / Sintoma | Causa Raiz | Arquivos | Correção Aplicada |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **BUG-030** | **Baixo** | `skycraft_tts.mp3` e `skycraft_codex_out.txt` sobravam em `%TEMP%` | `on_exit` só removia `skycraft_frame.jpg`. | `src/ui.rs` | Limpeza dos 3 arquivos temporários no `on_exit`. |
| **BUG-029** | **Médio** | Respostas começando com `-` quebravam o `edge-tts` e URLs eram soletradas | `--text "- Item"` confundia o `argparse`; URLs não eram filtradas. | `src/voice/speaker.rs` | Uso de `--text=<texto>` + remoção de URLs (`http://`/`https://`), quebras de linha e hifens iniciais no `sanitize_for_speech`. |
| **BUG-028** | **Médio** | Trocar de modelo no menu causava cold-start na próxima fala | `set_model` não reiniciava nem pré-aquecia a nova sessão. | `src/providers/antigravity.rs`, `src/ui.rs` | Criado `switch_model_and_prewarm` disparado em background ao clicar no modelo. |
| **BUG-027** | **Alto** | Status `agy usage` não atualizava após clicar em "Conectar" | `check_auth_status` só rodava uma vez na inicialização. | `src/ui.rs` | Re-dispara `check_auth_status` automaticamente sempre que o menu é aberto. |
| **BUG-026** | **Alto** | `mci_close()` na thread da UI era ignorado pelo Win32 MCI | Win32 MCI exige thread-affinity (mesma thread que abriu o alias `skytts`). | `src/voice/speaker.rs` | Removido `mci_close()` de `stop()`; o loop da thread dona fecha `skytts` via `interrupt`. |
| **BUG-025** | **Crítico** | `edge-tts.exe` bloqueava a thread sem timeout e não morria no `stop()` | `cmd.status()` síncrono mantinha `tts_speaking = true` em falha de rede. | `src/voice/speaker.rs` | Trocado para `cmd.spawn()` + polling `try_wait()` (40ms, timeout 6s) com `child.kill()` imediato e fallback para Maria Offline. |

---

## v0.1.3 — Auditoria de Segurança, Resiliência de Provedores e Parser JSON (6 Bugs Corrigidos)

| ID | Severidade | Bug / Sintoma | Causa Raiz | Arquivos | Correção Aplicada |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **BUG-024** | **Baixo** | Warning do `cargo clippy` em `fast_commands.rs` | Uso de `iter().any(\|&w\| stripped == w)` em slice. | `src/fast_commands.rs` | Substituído por `cancel_words.contains(&stripped)` (0 warnings no `clippy`). |
| **BUG-023** | **Médio** | Status `[OK]`/`[--]` dos CLIs ficava congelado até reiniciar o app | `provider_status` era detectado apenas no `SkycraftOrbApp::new`. | `src/ui.rs` | Re-escaneia automaticamente os CLIs no `PATH` ao abrir o menu com clique direito. |
| **BUG-022** | **Médio** | `Enter` final de `TypeText` podia virar `Ctrl+Enter` se o usuário tocasse no teclado | Modificadores não eram rechecados antes do `Key::Return`. | `src/control.rs` | Recheca `guard.is_killed()` e `human_holding_modifier()` antes de disparar `Return`. |
| **BUG-021** | **Alto** | `ui_click` em botões sensíveis (*Excluir, Enviar, Pagar*) executava sem confirmação | `detect_risky_action` só inspecionava `Hotkey` e `TypeText`. | `src/safety.rs` | Adicionada verificação de palavras destrutivas em `DesktopAction::UiClick` acionando confirmação âmbar. |
| **BUG-020** | **Alto** | `Claude`, `Codex` e `Gemini` sem timeout nem cancelamento ao apertar `Alt+Esc` | Apenas `antigravity.rs` usava `kill_on_drop` + `tokio::select!`. | `src/providers/mod.rs`, `claude.rs`, `codex.rs`, `gemini.rs` | Criado helper `run_cancellable_cli` com `kill_on_drop(true)`, timeout de 45s e cancelamento instantâneo. |
| **BUG-019** | **Alto** | Parser JSON falhava quando a IA incluía `{}` extras na explicação | `find('{')..rfind('}')` capturava texto inválido entre dois objetos. | `src/providers/mod.rs` | Extração prioritária de blocos ```` ```json ```` + varredura de objetos `{ ... }` balanceados respeitando strings/escapes. |

---

## v0.1.2 — Auditoria de Concorrência, Multi-Monitor e Whisper (6 Bugs Corrigidos)

| ID | Severidade | Bug / Sintoma | Causa Raiz | Arquivos | Correção Aplicada |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **BUG-018** | **Baixo** | Versão em `Cargo.toml` desatualizada (`0.1.0`) | Tag GitHub avançou sem bump no manifesto Rust. | `Cargo.toml` | Atualizado para `version = "0.1.2"`. |
| **BUG-017** | **Médio** | Falar *"cancela"* / *"esquece"* / *"nada não"* chamava a IA | Stop-words isoladas não eram interceptadas localmente. | `src/fast_commands.rs` | Interceptação `< 1 ms` respondendo `"Tudo bem."` sem chamar IA. |
| **BUG-016** | **Médio** | Cliques rejeitados em setups com 2 monitores | `validate_bounds` validava apenas contra `(0..w, 0..h)` do monitor primário. | `src/win_hooks.rs`, `src/control.rs` | Validação usando `virtual_screen_bounds()` (`SM_XVIRTUALSCREEN..SM_CXVIRTUALSCREEN`). |
| **BUG-015** | **Médio** | Loop de 2–4 palavras alternadas no Whisper (`"abre o abre o abre o"`) | Trava anterior detectava apenas repetição de 1 único token seguido. | `src/voice/whisper.rs` | Adicionado `detect_ngram_cycle` (2..=4 tokens repetidos 3x) com corte da cauda repetida. |
| **BUG-014** | **Alto** | `cached_early` vazando se o usuário pausasse a bolinha no meio do hangover | Worker do Whisper não verificava `listening_enabled` em `Early`/`ConfirmEarly`. | `src/ui.rs` | Passado `listening_voice` para o worker; descarta `cached_early` se mutado. |
| **BUG-013** | **Alto** | `prewarm_session` travava `Mutex` do `agy` durante o boot impedindo cancelar | `PersistentAgy::spawn()` rodava dentro do `AGY_SESSION.lock().await`. | `src/providers/antigravity.rs` | `spawn()` movido para fora do `Mutex` + aquisição do lock em `tokio::select!` com `kill_wait`. |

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
