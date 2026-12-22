use crate::safety::SafetyGuard;
use crate::ui_tree;
use crate::win_hooks;
use anyhow::{Result, anyhow};
use enigo::{Axis, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DesktopAction {
    Click { x: i32, y: i32 },
    DoubleClick { x: i32, y: i32 },
    RightClick { x: i32, y: i32 },
    Move { x: i32, y: i32 },
    /// Mouse-free click via Windows UI Automation InvokePattern / TogglePattern / SelectionItemPattern.
    UiClick { name: String },
    /// Mouse-free text input via Windows UI Automation ValuePattern.
    UiType { name: String, text: String },
    TypeText { text: String, press_enter: Option<bool> },
    Hotkey { keys: Vec<String> },
    Scroll { delta: i32 },
    Wait { ms: u64 },
    Reply { message: String },
    Done { message: String },
}

impl DesktopAction {
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            DesktopAction::Click { .. }
                | DesktopAction::DoubleClick { .. }
                | DesktopAction::RightClick { .. }
                | DesktopAction::UiClick { .. }
                | DesktopAction::UiType { .. }
                | DesktopAction::TypeText { .. }
                | DesktopAction::Hotkey { .. }
                | DesktopAction::Scroll { .. }
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDecision {
    pub thought: String,
    /// Preferred: batch of sequential actions executed in 1 AI turn (4x-5x faster).
    #[serde(default)]
    pub actions: Vec<DesktopAction>,
    /// Backwards-compatible single action fallback.
    #[serde(default)]
    pub action: Option<DesktopAction>,
    /// If true, Skycraft pauses and asks user confirmation before executing.
    #[serde(default)]
    pub needs_confirmation: bool,
    #[serde(default)]
    pub confirm_prompt: Option<String>,
}

impl AgentDecision {
    pub fn into_action_list(self) -> (String, Vec<DesktopAction>, bool, Option<String>) {
        let mut list = self.actions;
        if list.is_empty()
            && let Some(single) = self.action
        {
            list.push(single);
        }
        (
            self.thought,
            list,
            self.needs_confirmation,
            self.confirm_prompt,
        )
    }
}

fn validate_bounds(x: i32, y: i32, bounds: Option<(u32, u32)>) -> Result<()> {
    if bounds.is_some() {
        let (min_x, min_y, max_x, max_y) = win_hooks::virtual_screen_bounds();
        if x < min_x || y < min_y || x >= max_x || y >= max_y {
            return Err(anyhow!(
                "Coordenada ({x}, {y}) fora do virtual screen ({min_x}..{max_x}, {min_y}..{max_y}) — rejeitada"
            ));
        }
    }
    Ok(())
}

/// Executes a single desktop action with:
/// - Strict coordinate bounds rejection (no silent edge clamping)
/// - `EVENT_TAG` Win32 `SendInput` for mouse actions (human mouse move instantly interrupts!)
/// - `GetAsyncKeyState` modifier guard before typing
/// - Mouse-free UI Automation (`UiClick` / `UiType`)
pub fn execute_action(
    action: &DesktopAction,
    guard: &SafetyGuard,
    bounds: Option<(u32, u32)>,
    agent_acting: Option<&AtomicBool>,
) -> Result<String> {
    if guard.is_killed() {
        return Err(anyhow!("Execução interrompida pelo Kill Switch"));
    }

    if let Some(flag) = agent_acting {
        flag.store(true, Ordering::SeqCst);
    }

    let result = match action {
        DesktopAction::Click { x, y } => {
            validate_bounds(*x, *y, bounds)?;
            win_hooks::send_tagged_click(*x, *y, false, false);
            Ok(format!("Clique em ({x}, {y})"))
        }
        DesktopAction::DoubleClick { x, y } => {
            validate_bounds(*x, *y, bounds)?;
            win_hooks::send_tagged_click(*x, *y, false, true);
            Ok(format!("Duplo clique em ({x}, {y})"))
        }
        DesktopAction::RightClick { x, y } => {
            validate_bounds(*x, *y, bounds)?;
            win_hooks::send_tagged_click(*x, *y, true, false);
            Ok(format!("Clique direito em ({x}, {y})"))
        }
        DesktopAction::Move { x, y } => {
            validate_bounds(*x, *y, bounds)?;
            win_hooks::send_tagged_move(*x, *y);
            Ok(format!("Mouse movido para ({x}, {y})"))
        }
        DesktopAction::UiClick { name } => ui_tree::uia_invoke_by_name(name),
        DesktopAction::UiType { name, text } => ui_tree::uia_set_value_by_name(name, text),
        DesktopAction::TypeText { text, press_enter } => {
            if win_hooks::human_holding_modifier() {
                return Err(anyhow!(
                    "Usuário segurando tecla modificadora (Ctrl/Alt/Shift/Win) — digitação abortada"
                ));
            }
            // Temporarily lower acting hook during Enigo keyboard SendInput (untagged)
            if let Some(flag) = agent_acting {
                flag.store(false, Ordering::SeqCst);
            }
            let mut enigo = Enigo::new(&Settings::default())
                .map_err(|e| anyhow!("Falha ao iniciar Enigo: {e:?}"))?;
            enigo.text(text)?;
            if press_enter.unwrap_or(false) {
                std::thread::sleep(Duration::from_millis(40));
                if guard.is_killed() || win_hooks::human_holding_modifier() {
                    return Err(anyhow!(
                        "Enter final abortado (Kill Switch ou tecla modificadora pressionada)"
                    ));
                }
                enigo.key(Key::Return, Direction::Click)?;
            }
            Ok(format!("Digitado: \"{}\"", truncate(text, 40)))
        }
        DesktopAction::Hotkey { keys } => {
            if win_hooks::human_holding_modifier() {
                return Err(anyhow!(
                    "Usuário segurando tecla modificadora — atalho abortado"
                ));
            }
            if let Some(flag) = agent_acting {
                flag.store(false, Ordering::SeqCst);
            }
            let mut enigo = Enigo::new(&Settings::default())
                .map_err(|e| anyhow!("Falha ao iniciar Enigo: {e:?}"))?;
            let parsed: Vec<Key> = keys.iter().filter_map(|k| parse_key(k)).collect();
            if parsed.is_empty() {
                return Err(anyhow!("Nenhuma tecla válida em Hotkey: {keys:?}"));
            }
            for k in &parsed {
                enigo.key(*k, Direction::Press)?;
            }
            std::thread::sleep(Duration::from_millis(40));
            for k in parsed.iter().rev() {
                enigo.key(*k, Direction::Release)?;
            }
            Ok(format!("Atalho: {}", keys.join("+")))
        }
        DesktopAction::Scroll { delta } => {
            if let Some(flag) = agent_acting {
                flag.store(false, Ordering::SeqCst);
            }
            let mut enigo = Enigo::new(&Settings::default())
                .map_err(|e| anyhow!("Falha ao iniciar Enigo: {e:?}"))?;
            enigo.scroll(*delta, Axis::Vertical)?;
            Ok(format!("Scroll vertical: {delta}"))
        }
        DesktopAction::Wait { ms } => {
            let clamped = (*ms).min(5000);
            std::thread::sleep(Duration::from_millis(clamped));
            Ok(format!("Aguardou {clamped}ms"))
        }
        DesktopAction::Reply { message } => Ok(format!("Resposta: {message}")),
        DesktopAction::Done { message } => Ok(format!("Concluído: {message}")),
    };

    if let Some(flag) = agent_acting {
        flag.store(false, Ordering::SeqCst);
    }

    result
}

fn parse_key(raw: &str) -> Option<Key> {
    match raw.trim().to_lowercase().as_str() {
        "ctrl" | "control" => Some(Key::Control),
        "alt" => Some(Key::Alt),
        "shift" => Some(Key::Shift),
        "win" | "meta" | "super" | "cmd" => Some(Key::Meta),
        "enter" | "return" => Some(Key::Return),
        "tab" => Some(Key::Tab),
        "esc" | "escape" => Some(Key::Escape),
        "space" => Some(Key::Space),
        "backspace" => Some(Key::Backspace),
        "delete" | "del" => Some(Key::Delete),
        "up" => Some(Key::UpArrow),
        "down" => Some(Key::DownArrow),
        "left" => Some(Key::LeftArrow),
        "right" => Some(Key::RightArrow),
        "home" => Some(Key::Home),
        "end" => Some(Key::End),
        "pageup" => Some(Key::PageUp),
        "pagedown" => Some(Key::PageDown),
        "f1" => Some(Key::F1),
        "f2" => Some(Key::F2),
        "f3" => Some(Key::F3),
        "f4" => Some(Key::F4),
        "f5" => Some(Key::F5),
        "f6" => Some(Key::F6),
        "f7" => Some(Key::F7),
        "f8" => Some(Key::F8),
        "f9" => Some(Key::F9),
        "f10" => Some(Key::F10),
        "f11" => Some(Key::F11),
        "f12" => Some(Key::F12),
        "media_play_pause" => Some(Key::MediaPlayPause),
        "media_next" => Some(Key::MediaNextTrack),
        "media_prev" => Some(Key::MediaPrevTrack),
        "volume_up" => Some(Key::VolumeUp),
        "volume_down" => Some(Key::VolumeDown),
        "volume_mute" => Some(Key::VolumeMute),
        single if single.chars().count() == 1 => single.chars().next().map(Key::Unicode),
        _ => None,
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max).collect::<String>())
    }
}
