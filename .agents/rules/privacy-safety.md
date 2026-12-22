---
description: Regras de privacidade fail-closed, segurança de ações arriscadas e zero segredos no Skycraft.
---

# Regras — Privacidade & Segurança

- **Zero segredos:** Toda autenticação delega aos CLIs oficiais (`agy`, `claude`, `codex`, `gemini`). Nunca gravar API keys, tokens ou cookies no código, configs ou logs.
- **Privacidade Fail-Closed (`capture.rs` / `ui_tree.rs`):** Sempre inspecionar `ui_tree` antes do screenshot e aplicar `mask_password_rects` (`+6 px`) sobre campos `IsPassword`; nunca expor valores de senha.
- **Ações arriscadas (`safety.rs` / `ui.rs`):** Qualquer ação destrutiva (`Alt+F4`, `Delete`, `Ctrl+W`, comandos destrutivos, botões `UiClick` como *Excluir/Enviar/Pagar/Finalizar compra*) exige confirmação explícita com settle de 500 ms.
- **Limpeza ao sair (`ui.rs`):** Remover arquivos temporários (`skycraft_frame.jpg`, `skycraft_tts.mp3`, `skycraft_codex_out.txt`) e encerrar o processo `agy.exe` persistente no `on_exit`.
