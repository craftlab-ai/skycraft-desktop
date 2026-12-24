use crate::app_index::{self, LaunchOutcome};
use crate::cursor_overlay::{self, ClickVisual};
use crate::safety::SafetyGuard;
use crate::screen_overlay::{self, AnnotationColor};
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
    /// OS-level fast app launcher/focuser backed by the local Windows app index.
    LaunchApp { query: String },
    /// OS-level window switcher via Win32 `EnumWindows` + `SetForegroundWindow`.
    FocusWindow { target: String },
    /// Opens any `http://` or `https://` URL visibly in the user's real Windows browser.
    OpenUrl { url: String },
    /// Clicks a DOM element by `[id]` directly via Chrome/Edge DevTools Protocol (CDP, ~50ms).
    BrowserClick { id: usize },
    /// Types directly into a DOM input/contenteditable element by `[id]` via CDP (LinkedIn/Gmail/forms).
    BrowserType {
        id: usize,
        text: String,
        #[serde(default)]
        press_enter: Option<bool>,
    },
    /// Navigates the active CDP browser tab directly to `url`.
    BrowserNavigate { url: String },
    /// Clicks an element identified by its visual Set-of-Marks numeric badge (`[1]`, `[2]`, ...).
    SomClick { id: usize },
    /// Guide Mode: draws a click-through highlight box over the screen without clicking.
    AnnotateBox {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        ttl_ms: Option<u64>,
    },
    /// Guide Mode: draws a click-through arrow pointing to a target on screen.
    AnnotateArrow {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        ttl_ms: Option<u64>,
    },
    /// Guide Mode: draws a floating callout text badge on screen.
    AnnotateLabel {
        x: i32,
        y: i32,
        text: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        ttl_ms: Option<u64>,
    },
    /// Clears all active Guide Mode screen annotations.
    ClearAnnotations,
    Wait { ms: u64 },
    Reply { message: String },
    Done { message: String },
}

/// Coordinate space declared by the AI when returning `(x, y)` actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordSpace {
    /// Real Windows virtual screen pixels (default; matches UI Automation & Set-of-Marks).
    #[default]
    Screen,
    /// Pixels relative to the resized JPEG screenshot (`image_width x image_height`).
    Image,
    /// Normalized 0..=1000 coordinates relative to the captured monitor.
    Norm1000,
}

/// Geometric mapping between screenshot image pixels and real Windows virtual screen pixels.
#[derive(Debug, Clone, Copy)]
pub struct CoordMap {
    pub screen_w: u32,
    pub screen_h: u32,
    pub image_w: u32,
    pub image_h: u32,
    pub monitor_x: i32,
    pub monitor_y: i32,
}

impl DesktopAction {
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            DesktopAction::Click { .. }
                | DesktopAction::DoubleClick { .. }
                | DesktopAction::RightClick { .. }
                | DesktopAction::SomClick { .. }
                | DesktopAction::UiClick { .. }
                | DesktopAction::UiType { .. }
                | DesktopAction::TypeText { .. }
                | DesktopAction::Hotkey { .. }
                | DesktopAction::Scroll { .. }
                | DesktopAction::LaunchApp { .. }
                | DesktopAction::FocusWindow { .. }
                | DesktopAction::OpenUrl { .. }
                | DesktopAction::BrowserClick { .. }
                | DesktopAction::BrowserType { .. }
                | DesktopAction::BrowserNavigate { .. }
        )
    }

    /// Returns true if this action carries raw `(x, y)` screen/image coordinates.
    pub fn uses_xy_coords(&self) -> bool {
        matches!(
            self,
            DesktopAction::Click { .. }
                | DesktopAction::DoubleClick { .. }
                | DesktopAction::RightClick { .. }
                | DesktopAction::Move { .. }
                | DesktopAction::AnnotateBox { .. }
                | DesktopAction::AnnotateArrow { .. }
                | DesktopAction::AnnotateLabel { .. }
        )
    }

    /// Converts coordinates from `space` (`Image` or `Norm1000`) into real virtual-desktop pixels.
    pub fn remap_coords(self, space: CoordSpace, map: CoordMap) -> Self {
        if space == CoordSpace::Screen || map.screen_w == 0 || map.screen_h == 0 {
            return self;
        }
        let (src_w, src_h) = match space {
            CoordSpace::Screen => return self,
            CoordSpace::Image => (map.image_w.max(1) as f64, map.image_h.max(1) as f64),
            CoordSpace::Norm1000 => (1000.0, 1000.0),
        };
        let sx = map.screen_w as f64 / src_w;
        let sy = map.screen_h as f64 / src_h;
        let map_x = |v: i32| map.monitor_x + ((v as f64) * sx).round() as i32;
        let map_y = |v: i32| map.monitor_y + ((v as f64) * sy).round() as i32;
        let map_w = |v: i32| ((v as f64) * sx).round() as i32;
        let map_h = |v: i32| ((v as f64) * sy).round() as i32;

        match self {
            DesktopAction::Click { x, y } => DesktopAction::Click {
                x: map_x(x),
                y: map_y(y),
            },
            DesktopAction::DoubleClick { x, y } => DesktopAction::DoubleClick {
                x: map_x(x),
                y: map_y(y),
            },
            DesktopAction::RightClick { x, y } => DesktopAction::RightClick {
                x: map_x(x),
                y: map_y(y),
            },
            DesktopAction::Move { x, y } => DesktopAction::Move {
                x: map_x(x),
                y: map_y(y),
            },
            DesktopAction::AnnotateBox {
                x,
                y,
                width,
                height,
                label,
                color,
                ttl_ms,
            } => DesktopAction::AnnotateBox {
                x: map_x(x),
                y: map_y(y),
                width: map_w(width),
                height: map_h(height),
                label,
                color,
                ttl_ms,
            },
            DesktopAction::AnnotateArrow {
                from_x,
                from_y,
                to_x,
                to_y,
                label,
                color,
                ttl_ms,
            } => DesktopAction::AnnotateArrow {
                from_x: map_x(from_x),
                from_y: map_y(from_y),
                to_x: map_x(to_x),
                to_y: map_y(to_y),
                label,
                color,
                ttl_ms,
            },
            DesktopAction::AnnotateLabel {
                x,
                y,
                text,
                color,
                ttl_ms,
            } => DesktopAction::AnnotateLabel {
                x: map_x(x),
                y: map_y(y),
                text,
                color,
                ttl_ms,
            },
            other => other,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDecision {
    pub thought: String,
    /// Coordinate space used by raw `(x, y)` actions in this decision (`screen` | `image` | `norm1000`).
    #[serde(default)]
    pub coord_space: CoordSpace,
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

struct ActingGuard<'a>(Option<&'a AtomicBool>);

impl<'a> ActingGuard<'a> {
    fn enter(flag: Option<&'a AtomicBool>) -> Self {
        if let Some(f) = flag {
            f.store(true, Ordering::SeqCst);
        }
        Self(flag)
    }
}

impl Drop for ActingGuard<'_> {
    fn drop(&mut self) {
        if let Some(f) = self.0 {
            f.store(false, Ordering::SeqCst);
        }
    }
}

struct TypingBadgeGuard;

impl Drop for TypingBadgeGuard {
    fn drop(&mut self) {
        cursor_overlay::clear_typing();
    }
}

fn new_tagged_enigo() -> Result<Enigo> {
    let settings = Settings {
        windows_dw_extra_info: Some(win_hooks::EVENT_TAG),
        ..Default::default()
    };
    Enigo::new(&settings).map_err(|e| anyhow!("Falha ao iniciar Enigo: {e:?}"))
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
/// - RAII `ActingGuard` so `agent_acting` NEVER leaks `true` on error/early-return/panic
/// - Smooth ease-out real mouse glide + click ripple + `"Skycraft"` badge (`EVENT_TAG`)
/// - Custom virtual Skycraft arrow + typing bubble for mouse-free UI Automation (`UiClick`/`UiType`)
/// - `EVENT_TAG`-stamped `Enigo` so Kill Switch remains 100% active during typing/hotkeys/scroll
pub fn execute_action(
    action: &DesktopAction,
    guard: &SafetyGuard,
    bounds: Option<(u32, u32)>,
    agent_acting: Option<&AtomicBool>,
) -> Result<String> {
    if guard.is_killed() {
        cursor_overlay::hide();
        return Err(anyhow!("Execução interrompida pelo Kill Switch"));
    }

    let _acting_guard = ActingGuard::enter(agent_acting);

    match action {
        DesktopAction::Click { x, y } => {
            validate_bounds(*x, *y, bounds)?;
            win_hooks::send_tagged_smooth_move(*x, *y, guard)?;
            if guard.is_killed() {
                cursor_overlay::hide();
                return Err(anyhow!("Execução interrompida pelo Kill Switch"));
            }
            cursor_overlay::trigger_real_click(*x, *y, ClickVisual::Left);
            win_hooks::send_tagged_click(*x, *y, false, false)?;
            Ok(format!("Clique em ({x}, {y})"))
        }
        DesktopAction::DoubleClick { x, y } => {
            validate_bounds(*x, *y, bounds)?;
            win_hooks::send_tagged_smooth_move(*x, *y, guard)?;
            if guard.is_killed() {
                cursor_overlay::hide();
                return Err(anyhow!("Execução interrompida pelo Kill Switch"));
            }
            cursor_overlay::trigger_real_click(*x, *y, ClickVisual::Double);
            win_hooks::send_tagged_click(*x, *y, false, true)?;
            Ok(format!("Duplo clique em ({x}, {y})"))
        }
        DesktopAction::RightClick { x, y } => {
            validate_bounds(*x, *y, bounds)?;
            win_hooks::send_tagged_smooth_move(*x, *y, guard)?;
            if guard.is_killed() {
                cursor_overlay::hide();
                return Err(anyhow!("Execução interrompida pelo Kill Switch"));
            }
            cursor_overlay::trigger_real_click(*x, *y, ClickVisual::Right);
            win_hooks::send_tagged_click(*x, *y, true, false)?;
            Ok(format!("Clique direito em ({x}, {y})"))
        }
        DesktopAction::Move { x, y } => {
            validate_bounds(*x, *y, bounds)?;
            win_hooks::send_tagged_smooth_move(*x, *y, guard)?;
            Ok(format!("Mouse movido para ({x}, {y})"))
        }
        DesktopAction::UiClick { name } => ui_tree::uia_invoke_by_name(name, |cx, cy| {
            cursor_overlay::glide_virtual_arrow(cx, cy, guard, Some(ClickVisual::Left), false)
        }),
        DesktopAction::UiType { name, text } => {
            let _typing_guard = TypingBadgeGuard;
            let summary = ui_tree::uia_set_value_by_name(name, text, |cx, cy| {
                cursor_overlay::glide_virtual_arrow(cx, cy, guard, None, true)
            })?;
            // Keep typing indicator briefly visible so the user sees where Skycraft wrote
            std::thread::sleep(Duration::from_millis(220));
            Ok(summary)
        }
        DesktopAction::TypeText { text, press_enter } => {
            if win_hooks::human_holding_modifier() {
                return Err(anyhow!(
                    "Usuário segurando tecla modificadora (Ctrl/Alt/Shift/Win) — digitação abortada"
                ));
            }
            if let Some((cx, cy)) = win_hooks::get_cursor_pos() {
                cursor_overlay::show_typing_at(cx, cy, false);
            }
            let _typing_guard = TypingBadgeGuard;

            let mut enigo = new_tagged_enigo()?;
            // For multi-line or long Portuguese text (LinkedIn posts, documents, emails),
            // paste via Win32 Unicode clipboard + tagged Ctrl+V for instant, 100% accent-safe input.
            let use_clipboard = text.contains('\n') || text.chars().count() >= 25;
            let pasted = if use_clipboard {
                match win_hooks::swap_clipboard_unicode(text) {
                    Ok(prev_clip) => {
                        let paste_ok = press_and_release_keys(
                            &mut enigo,
                            &[Key::Control, Key::Unicode('v')],
                            Duration::from_millis(35),
                        );
                        std::thread::sleep(Duration::from_millis(70));
                        win_hooks::restore_clipboard_unicode(prev_clip);
                        paste_ok.is_ok()
                    }
                    Err(_) => false,
                }
            } else {
                false
            };
            if !pasted {
                enigo.text(text)?;
            }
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
            let parsed = parse_hotkey_list(keys)?;
            let mut enigo = new_tagged_enigo()?;
            press_and_release_keys(&mut enigo, &parsed, Duration::from_millis(40))?;
            Ok(format!("Atalho: {}", keys.join("+")))
        }
        DesktopAction::Scroll { delta } => {
            let mut enigo = new_tagged_enigo()?;
            enigo.scroll(*delta, Axis::Vertical)?;
            Ok(format!("Scroll vertical: {delta}"))
        }
        DesktopAction::LaunchApp { query } => match app_index::launch_or_focus_app(query, guard, false)? {
            LaunchOutcome::Focused {
                display_name,
                window_title,
            } => Ok(format!("Focado app \"{display_name}\" ({window_title})")),
            LaunchOutcome::Launched { display_name } => {
                Ok(format!("Iniciado app \"{display_name}\""))
            }
        },
        DesktopAction::FocusWindow { target } => {
            let title = app_index::focus_window_by_query(target, guard)?;
            Ok(format!("Focada janela: \"{title}\""))
        }
        DesktopAction::OpenUrl { url } => {
            let trimmed = url.trim();
            if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
                return Err(anyhow!(
                    "URL inválida em open_url (precisa começar com http:// ou https://): \"{trimmed}\""
                ));
            }
            app_index::open_url_in_browser(trimmed)?;
            Ok(format!("URL aberta no navegador: {trimmed}"))
        }
        DesktopAction::BrowserClick { id } => Err(anyhow!(
            "BrowserClick [{id}] precisa ser executado no contexto da sessão CDP ativa"
        )),
        DesktopAction::BrowserType { id, .. } => Err(anyhow!(
            "BrowserType [{id}] precisa ser executado no contexto da sessão CDP ativa"
        )),
        DesktopAction::BrowserNavigate { url } => {
            let trimmed = url.trim();
            if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
                return Err(anyhow!(
                    "URL inválida em browser_navigate: \"{trimmed}\""
                ));
            }
            app_index::open_url_in_browser(trimmed)?;
            Ok(format!("URL aberta no navegador: {trimmed}"))
        }
        DesktopAction::SomClick { id } => Err(anyhow!(
            "SomClick [{id}] precisa ser resolvido contra o mapa Set-of-Marks do frame atual"
        )),
        DesktopAction::AnnotateBox {
            x,
            y,
            width,
            height,
            label,
            color,
            ttl_ms,
        } => {
            validate_bounds(*x, *y, bounds)?;
            screen_overlay::add_box(
                *x,
                *y,
                *width,
                *height,
                label.clone(),
                AnnotationColor::from_name(color.as_deref()),
                *ttl_ms,
            );
            Ok(format!(
                "Destaque visual em ({x}, {y}, {width}x{height})"
            ))
        }
        DesktopAction::AnnotateArrow {
            from_x,
            from_y,
            to_x,
            to_y,
            label,
            color,
            ttl_ms,
        } => {
            validate_bounds(*to_x, *to_y, bounds)?;
            screen_overlay::add_arrow(
                *from_x,
                *from_y,
                *to_x,
                *to_y,
                label.clone(),
                AnnotationColor::from_name(color.as_deref()),
                *ttl_ms,
            );
            Ok(format!(
                "Seta guia de ({from_x}, {from_y}) para ({to_x}, {to_y})"
            ))
        }
        DesktopAction::AnnotateLabel {
            x,
            y,
            text,
            color,
            ttl_ms,
        } => {
            validate_bounds(*x, *y, bounds)?;
            screen_overlay::add_label(
                *x,
                *y,
                text.clone(),
                AnnotationColor::from_name(color.as_deref()),
                *ttl_ms,
            );
            Ok(format!("Legenda guia em ({x}, {y}): \"{}\"", truncate(text, 32)))
        }
        DesktopAction::ClearAnnotations => {
            screen_overlay::clear();
            Ok("Anotações da tela limpas".into())
        }
        DesktopAction::Wait { ms } => {
            let clamped = (*ms).min(5000);
            let mut remaining = clamped;
            while remaining > 0 {
                if guard.is_killed() {
                    cursor_overlay::hide();
                    return Err(anyhow!("Execução interrompida pelo Kill Switch"));
                }
                let slice = remaining.min(50);
                std::thread::sleep(Duration::from_millis(slice));
                remaining -= slice;
            }
            Ok(format!("Aguardou {clamped}ms"))
        }
        DesktopAction::Reply { message } => Ok(format!("Resposta: {message}")),
        DesktopAction::Done { message } => Ok(format!("Concluído: {message}")),
    }
}

/// Presses keys in order and ALWAYS releases every pressed key in reverse order (even if a
/// mid-sequence `enigo.key()` call returns `Err`), preventing stuck Ctrl/Alt/Shift modifiers.
fn press_and_release_keys(enigo: &mut Enigo, keys: &[Key], hold: Duration) -> Result<()> {
    let mut pressed = Vec::with_capacity(keys.len());
    let mut press_err = None;
    for &k in keys {
        match enigo.key(k, Direction::Press) {
            Ok(()) => pressed.push(k),
            Err(e) => {
                press_err = Some(e);
                break;
            }
        }
    }
    if press_err.is_none() && !pressed.is_empty() {
        std::thread::sleep(hold);
    }
    let mut release_err = None;
    for &k in pressed.iter().rev() {
        if let Err(e) = enigo.key(k, Direction::Release)
            && release_err.is_none()
        {
            release_err = Some(e);
        }
    }
    if let Some(e) = press_err {
        return Err(anyhow!("Falha ao pressionar tecla de atalho: {e:?}"));
    }
    if let Some(e) = release_err {
        return Err(anyhow!("Falha ao soltar tecla de atalho: {e:?}"));
    }
    Ok(())
}

fn parse_hotkey_list(keys: &[String]) -> Result<Vec<Key>> {
    if keys.is_empty() {
        return Err(anyhow!("Lista de teclas vazia em Hotkey"));
    }
    let mut parsed = Vec::with_capacity(keys.len());
    for raw in keys {
        let key = parse_key(raw)
            .ok_or_else(|| anyhow!("Tecla desconhecida em Hotkey: \"{raw}\" (lista: {keys:?})"))?;
        parsed.push(key);
    }
    Ok(parsed)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acting_guard_always_resets_flag_even_on_early_error() {
        let flag = AtomicBool::new(false);
        let guard = SafetyGuard::default();
        // Coordinate far outside any virtual screen must fail bounds check and still reset flag
        let res = execute_action(
            &DesktopAction::Click {
                x: -999_999,
                y: -999_999,
            },
            &guard,
            Some((1920, 1080)),
            Some(&flag),
        );
        assert!(res.is_err());
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[test]
    fn parse_hotkey_list_rejects_unknown_keys() {
        assert!(parse_hotkey_list(&["win".into(), "printscreen".into()]).is_err());
        assert!(parse_hotkey_list(&[]).is_err());
        assert_eq!(
            parse_hotkey_list(&["ctrl".into(), "c".into()]).unwrap().len(),
            2
        );
    }

    #[test]
    fn remap_coords_converts_image_and_norm1000_to_real_screen_pixels() {
        let map_offset = CoordMap {
            screen_w: 1920,
            screen_h: 1080,
            image_w: 1280,
            image_h: 720,
            monitor_x: 100,
            monitor_y: 50,
        };
        let click_img = DesktopAction::Click { x: 640, y: 360 }
            .remap_coords(CoordSpace::Image, map_offset);
        assert!(matches!(click_img, DesktopAction::Click { x: 1060, y: 590 }));

        let map_norm = CoordMap {
            screen_w: 2000,
            screen_h: 1000,
            image_w: 1280,
            image_h: 640,
            monitor_x: 0,
            monitor_y: 0,
        };
        let box_norm = DesktopAction::AnnotateBox {
            x: 500,
            y: 250,
            width: 100,
            height: 200,
            label: None,
            color: None,
            ttl_ms: None,
        }
        .remap_coords(CoordSpace::Norm1000, map_norm);
        assert!(matches!(
            box_norm,
            DesktopAction::AnnotateBox {
                x: 1000,
                y: 250,
                width: 200,
                height: 200,
                ..
            }
        ));

        // Screen coords stay untouched
        let unchanged = DesktopAction::Click { x: 400, y: 300 }
            .remap_coords(CoordSpace::Screen, map_offset);
        assert!(matches!(unchanged, DesktopAction::Click { x: 400, y: 300 }));
    }
}
