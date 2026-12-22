# Skycraft

Agente desktop de voz e controle de computador **100% em Rust** para Windows — inspirado no **OpenAI Sky/Skydive**, no **Freefall** e no modelo de assinaturas sem API key do **Orca.dev**.

---

## Principais Recursos

- **Bolinha Flutuante Transparente (`egui` 60 FPS):** interface *always-on-top* sem bordas que reage em tempo real ao volume do seu microfone (suavização assimétrica de ataque/queda).
- **100% Movido por Voz Local (\$0 em API):**
  - Captura contínua via WASAPI (`cpal`) com **pre-roll de 300 ms** (nunca corta a primeira sílaba), **VAD adaptativo com *Noise Escape*** (ignora cooler/ventilador constante) e ***EarlyTranscriber*** (começa a transcrever já aos `250 ms` de pausa).
  - Transcrição offline em Português (`pt-BR`) com **Whisper em Rust puro (`candle` + `openai/whisper-tiny`)**.
  - Resposta falada em Português via voz nativa do Windows (*Microsoft Maria*) com **trava anti-eco** e interrupção instantânea.
- **Integração Direta com suas Assinaturas (sem API key paga):**
  - **Antigravity (`agy` — Gemini Hydrogen Low)** em sessão persistente `stream-json` pré-aquecida (~1s por resposta)
  - **Claude Code (`claude`)**
  - **OpenAI Codex (`codex`)**
  - **Gemini CLI (`gemini`)**
- **Roteador Instantâneo Local (`< 5 ms`):** horas, data, abrir aplicativos comuns, controle de mídia/volume e atalhos básicos executam localmente em Rust sem chamar a IA.
- **Execução Rápida e Segura no Windows:**
  - **Fila de ações em lote** no mesmo turno da IA + **verificação visual em grade densa `256×160`** (recusa `"done"` falso e aborta loops travados após 3 tentativas).
  - **Cliques e digitação sem mover o mouse** via Windows UI Automation (`InvokePattern`, `TogglePattern`, `SelectionItemPattern`, `ValuePattern`).
  - **Hooks Win32 com `EVENT_TAG`:** mexer no mouse ou teclado humano interrompe o agente na hora; rejeição estrita de coordenadas fora do monitor.
  - **Privacidade Fail-Closed:** bloqueia janelas de bancos/cofres de senha e pinta **tarja preta automática** sobre campos `IsPassword` antes de salvar o screenshot.
  - **Confirmação à prova de acidente:** ações destrutivas (`Alt+F4`, `Delete`, `Ctrl+W`, exclusões) pausam a bolinha em **âmbar (`Confirmar?`)** com trava *settle* de `500 ms`.

---

## Controles da Bolinha

| Ação | Efeito |
| :--- | :--- |
| **Arrastar a bolinha** | Move para qualquer lugar da tela |
| **Clique esquerdo** (ou `Alt + Space`) | Pausa/ativa o microfone, silencia a fala, aprova confirmação ou interrompe tarefa |
| **Clique direito** | Abre/recolhe o mini-menu (trocar assinatura, voz de resposta, logs e sair) |
| **`Alt + Esc`** / **`Ctrl + Shift + Esc`** / **Duplo `Esc`** | Kill Switch imediato (para voz + ações) |
| **Mexer no mouse ou teclado durante ação** | Interrupção automática via hook Win32 (`EVENT_TAG`) |

---

## Estrutura do Projeto

```text
skycraft/
├── Cargo.toml
├── docs/
│   ├── ROADMAP_E_CRITICOS.md
│   └── ANALISE_FREEFALL_VS_SKYCRAFT.md
└── src/
    ├── main.rs               # Runtime Tokio, hotkeys globais e janela transparente egui
    ├── ui.rs                 # Bolinha 60 FPS, EarlyTranscriber e menu de assinaturas
    ├── agent.rs              # Loop autônomo, conversa rápida, verificação 256x160 e confirmação
    ├── fast_commands.rs      # Roteador instantâneo local (< 5 ms)
    ├── capture.rs            # Captura de tela xcap + grade 256x160 + tarja preta de senha
    ├── ui_tree.rs            # Windows UI Automation (IsPassword + InvokePattern/ValuePattern)
    ├── control.rs            # Executor de ações com bounds estritos e EVENT_TAG
    ├── win_hooks.rs          # Hooks WH_MOUSE_LL / WH_KEYBOARD_LL + SendInput marcado
    ├── safety.rs             # Kill Switch, janela sensível e detector de ações destrutivas
    ├── providers/            # Antigravity (agy stream-json), Claude, Codex e Gemini
    └── voice/                # Microfone WASAPI (mic.rs), Whisper Rust (whisper.rs) e TTS (speaker.rs)
```

---

## Como Executar

### 1. Download pronto (Windows)
Baixe o `skycraft.exe` na aba **[Releases](../../releases)** e execute diretamente.

### 2. Compilar do código-fonte
Requer Rust (`cargo`) no Windows 10/11:

```powershell
cargo build --release
.\target\release\skycraft.exe
```

Na primeira execução, o Skycraft baixa automaticamente o modelo `openai/whisper-tiny` (~75 MB) para o cache local do HuggingFace.

---

## Licença
MIT — consulte [LICENSE](LICENSE).
