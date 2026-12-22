---
name: release-skycraft
description: Ritual padronizado de verificação, bump de versão, build release e publicação no GitHub (craftlab-ai/skycraft-desktop) para o Skycraft Desktop.
---

# Release Skycraft

Execute sempre nesta ordem para publicar uma nova versão do **Skycraft**:

1. **Atualize a versão e documentação:**
   - Atualize `version` em `Cargo.toml`.
   - Registre entregas/decisões em `STATUS.md` e quaisquer bugs corrigidos em `docs/BUGS_E_CORRECOES.md`.
2. **Rode o guardrail mecânico completo:**
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\scripts\verify.ps1
   ```
   - Só avance se sair com `VERIFY_OK` (0 warnings no `cargo clippy -D warnings`, 0 segredos vazados e `cargo build --release` limpo).
3. **Commit, push e Release com executável:**
   ```powershell
   git add -A
   git commit -m "chore(release): vX.Y.Z - <resumo>"
   git push origin main
   gh release create vX.Y.Z "target\release\skycraft.exe" --repo craftlab-ai/skycraft-desktop --title "Skycraft vX.Y.Z" --notes "<notas>"
   ```
