---
trigger: always_on
description: Regra obrigatória de Small PRs, Merges Atômicos e Entrega Incremental — proibido Big Bang Merge.
---

# Regras — Merges Pequenos e Atômicos (Small PRs / Incremental Delivery)

Todo agente trabalhando neste repositório **DEVE** planejar, implementar e propor alterações em **merges pequenos, focados e atômicos**, evitando mudanças grandes de uma única vez (*Big Bang Merge* / *Mega-PR*).

## Princípios Obrigatórios

- **Escopo único (Atomicidade):** Cada PR, branch ou merge deve resolver **apenas 1 problema, 1 bug ou 1 fatia funcional bem delimitada**. Nunca combinar múltiplas features independentes nem misturar refatoração ampla com bugfix ou feature nova no mesmo merge.
- **Quebra prévia obrigatória (Decomposição / Vertical Slicing):** Se uma demanda for grande ou tocar múltiplos módulos/subsistemas, dividir **antes de codar** em merges sequenciais menores (ex.: *Stacked PRs* ou etapas independentes: 1º preparação/refatoração isolada → 2º implementação focada → 3º integração/ajuste).
- **Orçamento de tamanho por merge (Soft Cap):**
  - **Ideal:** até **3–5 arquivos de código** e **≤ 200–300 linhas alteradas** (desconsiderando lockfiles e arquivos gerados).
  - **Limite de alerta:** se o diff passar de **~400 linhas** ou **> 6 arquivos de código**, **pare e fatie** em merges menores antes de abrir PR ou continuar empilhando mudanças. Só ultrapasse com justificativa explícita e aprovação do usuário (ex.: rename mecânico puro).
- **Sem *Drive-by Refactoring* (Zero *Scope Creep*):** Não alterar, reformatar ou refatorar código fora do escopo exato do problema atual. Ao descobrir outro bug ou melhoria no caminho, apenas registrar/reportar para um merge separado.
- **Reversibilidade e `main` sempre verde:** Cada merge pequeno deve ser auto-contido, revisável em poucos minutos, reversível com `git revert` limpo e manter os testes/checks verdes isoladamente.
