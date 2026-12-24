# Análise Técnica: Freefall vs. Skycraft (O que importar para o Skycraft 100% Rust)

Auditoria baseada no código-fonte real de `walidboulanouar/freefall` (especialmente os módulos Rust para Windows em `clients/windows/`, `clients/core/` e `clients/brain/gate/`).

---

## Top 8 Técnicas Críticas que o Freefall tem e o Skycraft ainda NÃO tem (ou faz de forma simples)

### 1. *EarlyTranscriber* (Whisper Especulativo no *Hangover*) + *Noise Escape* no VAD
- **Onde está no Freefall:** `src/freefall/audio/early.py`, `src/freefall/audio/vad.py`, `src/freefall/audio/utterance.py`
- **O que o Skycraft perde hoje:** Hoje o Skycraft espera `550 ms` de silêncio *para só então começar* a rodar o Whisper. E um ventilador constante abaixo da voz pode segurar o fim da fala até estourar o timeout.
- **Como o Freefall resolve:**
  - **EarlyTranscriber:** Começa a transcrever em background após apenas `250 ms` de silêncio *enquanto* o hangover ainda corre. Quando você termina de falar, o texto já está quase pronto!
  - **Noise Escape:** Se um ruído ficar constante (`<= 6 dB` de variação por `750 ms`) abaixo do pico da voz, o VAD fecha a fala e atualiza o piso de ruído automaticamente.
  - **Higiene pré-STT:** Filtra silêncio digital (`< -55 dBFS`) antes de gastar CPU no Whisper e remove tags `[BLANK_AUDIO]`, `(cough)`, `♪`.

### 2. Interrupção Automática quando Você Mexe no Mouse ou Teclado (`EVENT_TAG` + Hooks Win32)
- **Onde está no Freefall:** `clients/windows/src/hooks.rs`, `clients/windows/src/win/input.rs`, `clients/core/src/safety.rs`
- **O que o Skycraft perde hoje:** Se você tentar mexer o mouse ou digitar enquanto o Skycraft está clicando, vocês "brigam" pelo cursor. Além disso, se você estiver segurando `Ctrl` ou `Shift` na hora que o agente digita, vira um atalho acidental!
- **Como o Freefall resolve:**
  - Grava uma assinatura (`EVENT_TAG = 0x05C7_D1FE`) em `dwExtraInfo` de todo `SendInput` do agente.
  - Um hook Win32 (`WH_KEYBOARD_LL` / `WH_MOUSE_LL`) ignora eventos com essa tag, mas **qualquer clique, tecla ou 3+ movimentos reais do seu mouse interrompem o agente na hora** e soltam todas as teclas pressionadas (`release_all`).
  - Antes de cada `SendInput`, verifica `GetAsyncKeyState` para nunca digitar enquanto o usuário segura `Ctrl/Alt/Shift/Win`.

### 3. Ações via UI Automation *sem Mover o Mouse* (`InvokePattern` / `ValuePattern`)
- **Onde está no Freefall:** `clients/windows/src/win/ax.rs`, `clients/windows/src/uia.rs`
- **O que o Skycraft perde hoje:** O Skycraft lê a árvore UIA só para pegar `(x, y)` e depois move o mouse físico com `enigo` — e faz isso em múltiplas chamadas COM lentas.
- **Como o Freefall resolve:**
  - Usa uma única `IUIAutomationCacheRequest` (`TreeScope_Subtree`) muito mais rápida.
  - Consegue clicar/digitar via `InvokePattern`, `TogglePattern` e `ValuePattern` direto no controle do Windows, **sem precisar sequer mover o mouse** e com 100% de precisão.

### 4. Verificação Pós-Ação + Bloqueio de `"done"` Falso + Detecção de Loop Travado
- **Onde está no Freefall:** `src/freefall/brain/loop.py` (`_settle`, `_verify_done`, `_after_repeat`), `src/freefall/capture/ring.py`
- **O que o Skycraft perde hoje:** Se o agente clicar num botão que não respondeu (ou apertar `Enter` num formulário que não submeteu) e responder `done`, o Skycraft diz *"Concluído"* mesmo sem nada ter mudado na tela!
- **Como o Freefall resolve:**
  - Compara o frame antes e depois da ação em uma grade densa (`256×160` células — não perde nem 1 letra digitada!).
  - Se a última ação foi mutante e **nenhum pixel mudou**, recusa o `done` e avisa a IA (*"a tela não mudou, tente clicar no botão diretamente"*).
  - Se repetir as mesmas ações 2x sem mudança visual, aborta no 3º ciclo como `stuck`.

### 5. Confirmação à Prova de Acidentes (*Approve Settle 500 ms*)
- **Onde está no Freefall:** `app/Sources/FreefallClient/UI/BuddyModel.swift`
- **O que o Skycraft perde hoje:** Quando a bolinha fica âmbar (`Confirmar?`), um clique seu que já estava a caminho pode aprovar uma ação perigosa sem querer nos primeiros milissegundos!
- **Como o Freefall resolve:** Ignora qualquer clique/Enter nos **primeiros 500 ms** após o pedido de confirmação aparecer, e nunca aceita confirmação vinda de evento injetado (`EVENT_TAG`).

### 6. Privacidade Fail-Closed: Mascaramento Automático de Campos de Senha (`IsPassword`)
- **Onde está no Freefall:** `clients/windows/src/uia.rs`, `app/Sources/FreefallClient/SecureFieldMask.swift`
- **O que o Skycraft perde hoje:** Hoje o Skycraft só bloqueia por palavras-chave no título da janela (ex: `"nubank"`, `"1password"`). Se você abrir uma tela de login num site qualquer (ex: painel interno), o screenshot pode capturar o campo de senha.
- **Como o Freefall resolve:** Detecta `UIA_IsPasswordPropertyId` na árvore UIA, nunca lê o valor dele e **pinta um retângulo preto sobre as coordenadas do campo de senha** antes de salvar o JPEG enviado à IA!

### 7. Normalização de Coordenadas no Centro do Pixel + Rejeição Fora dos Limites
- **Onde está no Freefall:** `clients/core/src/plan.rs` (`Mapping::to_global`), `clients/windows/src/frame.rs`
- **O que o Skycraft perde hoje:** Se a IA alucinar uma coordenada negativa ou fora do monitor (ex: `x = 9999`), o `enigo` clica na borda da tela por acidente.
- **Como o Freefall resolve:** Rejeita qualquer coordenada fora de `[0, w) × [0, h)` com erro explícito (sem *clamp* silencioso) e limita o lado maior em `MAX_EDGE` (protegendo monitores verticais/retrato).

### 8. Animação Assimétrica do Microfone + Gramática Instantânea Contextual (`again`, `BROWSER_ONLY`)
- **Onde está no Freefall:** `app/Sources/FreefallClient/UI/BuddyModel.swift`, `src/freefall/instant.py`
- **O que melhorar no Skycraft:**
  - **Animação mais orgânica:** Suavização assimétrica no nível de voz (`40 ms` ataque rápido / `180 ms` descida suave) e respiração só após 2s ocioso.
  - **Comandos contextuais no `fast_commands.rs`:** `desce mais` / `de novo` (repete o último scroll nos últimos 15s) e trava `BROWSER_ONLY` (atalhos como *"nova aba"*, *"recarrega"*, *"volta"* só rodam se a janela ativa for Chrome/Edge/Firefox).

---

## Prioridade Recomendada de Implementação no Skycraft
1. **Sprint A (Voz + Resposta Instantânea) — [CONCLUÍDO]:** *EarlyTranscriber* (transcreve já nos `250 ms`), *Noise Escape* + VAD espectral (300–3400 Hz), animação assimétrica da bolinha e comandos contextuais (`BROWSER_ONLY` + `de novo` / `desce mais`, `#21`).
2. **Sprint B (Segurança + Zero Erros de Clique) — [CONCLUÍDO]:** Hook Win32 com `EVENT_TAG`, *Approve Settle* de `500 ms`, rejeição de coordenadas fora da tela, tarja preta automática sobre campos `IsPassword` e Ring Buffer contínuo *fail-closed* (`#15`).
3. **Sprint C (Inteligência Real na Tela & Ecossistema) — [CONCLUÍDO]:** Verificação pós-ação em grade densa (`256×160`), cliques sem mover mouse (`InvokePattern`), Modo Guia com Anotações (`#10`), Quick Command Bar (`#11`), System Tray + Auto-Start (`#12`), Mid-Task Steering + Barge-in (`#13`), Tabela Mel oficial (`#14`), Streaming de ações (`#16`), Servidor MCP `skycraft mcp` (`#17`), Set-of-Marks (`#18`), Ollama/LM Studio (`#19`) e Modelo Duplo (`#20`).
