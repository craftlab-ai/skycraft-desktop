---
description: Regras técnicas obrigatórias para áudio, Win32 MCI, hooks de input e Whisper local no Skycraft.
---

# Regras — Win32, Áudio & Whisper

- **Win32 MCI (`speaker.rs`):** Toda chamada a `mciSendStringW` (`open`, `play`, `status`, `close` do alias `skytts`) DEVE rodar exclusivamente na thread dona do player. Nunca fechar ou consultar MCI a partir da thread de UI.
- **Anti-Eco (`speaker.rs` / `mic.rs`):** Manter `tts_speaking` ativo durante síntese/reprodução + margem de cauda (~360 ms) para o microfone não re-transcrever a própria fala.
- **Subprocessos (`providers/` / `speaker.rs`):** Nunca usar `cmd.status()` bloqueante na thread de áudio nem segurar `Mutex` durante `spawn()`. Todo CLI precisa de `CREATE_NO_WINDOW`, `kill_on_drop(true)`, timeout e cancelamento.
- **Whisper (`whisper.rs`):** Sempre preencher silêncio no PCM antes de `pcm_to_mel`, passar `&tokens` completo em `decoder.forward` e manter `detect_ngram_cycle` + `clean_transcript` cobertos por `cargo test`.
- **Multi-monitor (`control.rs` / `win_hooks.rs`):** Toda coordenada de mouse deve ser validada contra `win_hooks::virtual_screen_bounds()`.
