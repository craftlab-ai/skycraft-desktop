# Skycraft — Melhorias, Arquitetura e Itens Críticos

Documento vivo do projeto **Skycraft** (agente desktop 100% Rust + `egui`, estilo OpenAI Sky / Freefall, usando suas assinaturas existentes sem API key paga).

---

## 1. O que já está implementado e validado

### Camada Nativa Windows (100% Rust)
- **Bolinha flutuante transparente 60 FPS (`src/ui.rs`, `src/main.rs`)**: sem bordas, *always-on-top*, reage ao volume real do microfone, arrastável, menu com clique direito.
- **Captura de tela + Windows UI Automation (`src/capture.rs`, `src/ui_tree.rs`)**: captura nativa via `xcap` + leitura de botões/campos exatos da janela ativa ignorando a própria janela do `Skycraft`.
- **Controle nativo (`src/control.rs`)**: cliques, duplo clique, clique direito, digitação, atalhos e scroll via `enigo` (`SendInput`).

### Motor de Voz Local (\$0 em API)
- **Microfone contínuo + VAD adaptativo (`src/voice/mic.rs`)**: ajusta o piso de ruído ambiente dinamicamente via `cpal` (WASAPI).
- **Whisper local em Rust puro (`src/voice/whisper.rs`)**: `openai/whisper-base` via `candle` em português (`pt-BR`) com decoder completo + trava anti-repetição.
- **Voz de resposta + Trava Anti-Eco (`src/voice/speaker.rs`)**: *Microsoft Maria (`pt-BR`)* com trava `tts_speaking` (+400ms de margem) para a bolinha nunca ouvir a própria voz e parada imediata (*barge-in*).

### Integração por Assinatura (Estilo Orca.dev)
- **Antigravity / Gemini Hydrogen Medium (`src/providers/antigravity.rs`)**: sessão persistente `agy.exe --input-format stream-json --output-format stream-json` (~1.5s por turno após inicialização) + reconexão automática.
- **Claude Code (`src/providers/claude.rs`)**, **OpenAI Codex (`src/providers/codex.rs`)**, **Gemini CLI (`src/providers/gemini.rs`)**.

---

## 2. Melhorias Críticas Inspiradas no Freefall (Aplicadas Agora)

| # | Melhoria | Problema que resolve | Onde fica |
| :--- | :--- | :--- | :--- |
| **1** | **Fila de Múltiplas Ações em 1 Turno (`actions: [...]`)** | Evita gastar 4 chamadas de IA para tarefas simples (ex: `Win+R` → `notepad` → Enter → digitar texto). Fica **4x–5x mais rápido**. | `src/control.rs`, `src/providers/mod.rs`, `src/agent.rs` |
| **2** | **Modo Conversa Rápida sem Print** | Perguntas e cumprimentos pulam `xcap` + `uiautomation` e vão direto para a sessão quente do `agy` (~1.5s). | `src/agent.rs`, `src/providers/mod.rs` |
| **3** | **Confirmação Obrigatória em Ações de Risco** | Bloqueia ações destrutivas (`Alt+F4`, `Delete`, `Ctrl+W` ou flag `needs_confirmation` da IA) e muda a bolinha para **âmbar (`Confirmar?`)**, exigindo clique/confirmação antes de executar. | `src/safety.rs`, `src/agent.rs`, `src/ui.rs` |
| **4** | **Interrupção Instantânea (TTS + Automação)** | `Alt+Esc` (global), `Ctrl+Shift+Esc` (global), duplo `Esc` na bolinha ou clique durante execução calam a voz na hora e abortam a fila de ações. | `src/voice/speaker.rs`, `src/main.rs`, `src/ui.rs` |

---

## 3. Pontos Críticos para Não Esquecer (Próximas Fases)

> [!IMPORTANT]
> Mantenha estes itens no radar para as próximas evoluções do Skycraft:

1. **VAD Neural (Silero VAD em ONNX) + `melfilters.bytes` oficial da OpenAI**
   - *Por quê é crítico:* O VAD por energia adaptativa já ajuda bastante, mas em ambientes com TV/música um VAD neural (Silero) distingue voz humana de barulho com 98% de precisão. Embutir o `melfilters.bytes` oficial também melhora a precisão do Whisper em palavras curtas em português.
2. **Barge-in 100% por voz ("Para!" enquanto fala)**
   - *Por quê é crítico:* Hoje o microfone pausa durante o TTS para evitar eco em caixas de som. Com cancelamento de eco (AEC / fone de ouvido), você poderá interromper a bolinha falando *"para"* no meio da frase.
3. **Arquitetura Dividida (*Fast Model* + *Planner*)**
   - *Por quê é crítico:* Usar `gemini-4-hydrogen-low` para triagem rápida/conversa e `gemini-4-hydrogen-medium` (ou `gemini-4-neon-medium`) apenas para ações visuais complexas reduz latência e economiza cota.
4. **Visão Real via Set-of-Marks (SoM) em Apps Web/Electron**
   - *Por quê é crítico:* Apps como Chrome, WhatsApp Web e Discord nem sempre expõem todos os botões no Windows UI Automation. Desenhar etiquetas numéricas leves sobre áreas clicáveis no frame enviado à IA aumenta muito a precisão dos cliques.
5. **Modo Servidor MCP no próprio `skycraft.exe`**
   - *Por quê é crítico:* Igual ao Freefall, permitir que `agy`, Claude Code ou Codex chamem o `skycraft` diretamente como servidor MCP de controle de tela.
6. **System Tray + Iniciar com o Windows**
   - *Por quê é crítico:* Ícone na bandeja do relógio para gerenciar a bolinha sem ocupar a barra de tarefas e opção de auto-start no login do Windows.

---

## 4. Bugs Corrigidos na Auditoria de Estabilidade

- [x] **Race condition ao cancelar no meio da resposta (`antigravity.rs`, `agent.rs`, `ui.rs`)**: Adicionado `run_id` por tarefa + `tokio::select!` no `agy` para cancelar instantaneamente e ignorar eventos obsoletos.
- [x] **Processo zumbi `agy.exe` ao sair (`antigravity.rs`, `ui.rs`)**: Adicionado `kill_on_drop(true)` + `shutdown_session()` no `on_exit` do `eframe` + limpeza de `%TEMP%\skycraft_frame.jpg`.
- [x] **Primeira sílaba cortada no microfone (`mic.rs`)**: Adicionado buffer circular de pré-gravação (*pre-roll* de 300ms) antes do disparo do VAD.
- [x] **Crash do Codex no modo conversa sem screenshot (`codex.rs`)**: Só passa `-i <imagem>` quando o arquivo realmente existe.
- [x] **Voz continuando ao confirmar ação crítica (`ui.rs`)**: `speaker.stop()` chamado imediatamente ao clicar para confirmar.

---

## 5. Otimizações de Baixa Latência (Sem API Paga)

- [x] **Pré-aquecimento do `agy.exe` na abertura + `gemini-4-hydrogen-low`** (`antigravity.rs`, `ui.rs`): sessão já inicia quente junto com a bolinha e responde com menos latência de *thinking*.
- [x] **Roteador Instantâneo Local em Rust (`< 5 ms`)** (`fast_commands.rs`, `agent.rs`): horas, data, abrir apps (Bloco de Notas, Calculadora, Chrome, Edge, Explorador, Terminal, YouTube, WhatsApp), volume, mídia e atalhos (`Win+D`, copiar/colar/desfazer) executam sem chamar a IA.
- [x] **Whisper Tiny + VAD de `550 ms`** (`whisper.rs`, `mic.rs`): transcrição 2x–3x mais rápida na CPU e resposta quase imediata ao terminar de falar.
