use crate::win_hooks;
use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use uiautomation::UIAutomation;
use uiautomation::controls::ControlType;
use uiautomation::patterns::{
    UIInvokePattern, UISelectionItemPattern, UITogglePattern, UIValuePattern,
};
use uiautomation::types::{TreeScope, UIProperty};
use uiautomation::variants::Variant;

#[derive(Debug, Clone, Serialize)]
pub struct UiNode {
    pub name: String,
    pub control_type: String,
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiSnapshot {
    pub active_window: String,
    /// All visible top-level windows currently on screen (checked for fail-closed privacy).
    #[serde(skip)]
    pub visible_windows: Vec<String>,
    pub elements: Vec<UiNode>,
    /// Screen-space bounding boxes `(left, top, right, bottom)` of detected password inputs
    /// so `capture.rs` paints solid black rectangles over them before encoding JPEG.
    #[serde(skip)]
    pub password_rects: Vec<(i32, i32, i32, i32)>,
}

/// Inspects the active non-Skycraft top-level window (plus deep `IsPassword` fields across
/// visible windows) via Windows UI Automation. Fails closed if password inspection fails.
pub fn snapshot_active_ui(max_elements: usize) -> Result<UiSnapshot> {
    let automation = UIAutomation::new().context("Falha ao inicializar Windows UI Automation")?;
    let (window, active_window) = resolve_target_window(&automation)?;

    let mut visible_windows = win_hooks::visible_window_titles();
    if let Some(fg) = win_hooks::foreground_window_title()
        && !fg.eq_ignore_ascii_case("skycraft")
        && !visible_windows.iter().any(|t| t == &fg)
    {
        visible_windows.push(fg);
    }

    let mut password_rects = Vec::new();

    // 1. Deep native Win32 UIA search (`TreeScope::Descendants`, unlimited depth!) for `IsPassword == true`.
    //    Reaches deep `<input type="password">` inside Chrome/Edge/Electron (depth 10-20+).
    let pw_cond = automation
        .create_property_condition(UIProperty::IsPassword, Variant::from(true), None)
        .context("Falha ao criar filtro UIA IsPassword")?;

    let target_pw_els = window
        .find_all(TreeScope::Descendants, &pw_cond)
        .context("Falha na varredura profunda de campos de senha (fail-closed)")?;
    collect_element_rects(&target_pw_els, &mut password_rects);

    // Also scan other visible top-level windows (e.g. split-screen browser/password dialog)
    if let Ok(root) = automation.get_root_element()
        && let Ok(walker) = automation.get_control_view_walker()
        && let Ok(mut child) = walker.get_first_child(&root)
    {
        for _ in 0..16 {
            let name = child.get_name().unwrap_or_default();
            let is_win = child
                .get_control_type()
                .map(|c| c == ControlType::Window)
                .unwrap_or(false);
            let visible = child
                .get_bounding_rectangle()
                .map(|r| r.get_width() > 150 && r.get_height() > 100)
                .unwrap_or(false);
            if is_win
                && visible
                && !name.eq_ignore_ascii_case("skycraft")
                && !name.eq_ignore_ascii_case("program manager")
                && name != active_window
                && let Ok(other_pws) = child.find_all(TreeScope::Descendants, &pw_cond)
            {
                collect_element_rects(&other_pws, &mut password_rects);
            }
            match walker.get_next_sibling(&child) {
                Ok(next) => child = next,
                Err(_) => break,
            }
        }
    }

    // 2. Collect interactive elements from the active window (including negative multi-monitor coords)
    let (min_x, min_y, max_x, max_y) = win_hooks::virtual_screen_bounds();
    let mut elements = Vec::new();
    let matcher = automation
        .create_matcher()
        .from(window)
        .depth(8)
        .timeout(500);

    if let Ok(found) = matcher.find_all() {
        for el in found {
            let ct = el.get_control_type().ok();
            // Fail-closed on Edit fields: if `is_password()` fails on an Edit control, mask it!
            let is_pw = match el.is_password() {
                Ok(true) => true,
                Ok(false) => false,
                Err(_) => matches!(ct, Some(ControlType::Edit)),
            };
            if is_pw {
                push_rect_if_valid(&el, &mut password_rects);
                continue;
            }

            if elements.len() >= max_elements {
                continue;
            }

            let Some(ct) = ct else {
                continue;
            };
            if !is_interactive(ct) {
                continue;
            }

            let name = el.get_name().unwrap_or_default();
            let trimmed = name.trim();
            if trimmed.is_empty() || trimmed.len() > 80 {
                continue;
            }

            let Ok(rect) = el.get_bounding_rectangle() else {
                continue;
            };
            let w = rect.get_width();
            let h = rect.get_height();
            if w <= 2 || h <= 2 {
                continue;
            }

            let cx = rect.get_left() + w / 2;
            let cy = rect.get_top() + h / 2;
            if cx < min_x || cy < min_y || cx >= max_x || cy >= max_y {
                continue;
            }

            elements.push(UiNode {
                name: trimmed.to_string(),
                control_type: format!("{ct:?}"),
                x: cx,
                y: cy,
            });
        }
    }

    Ok(UiSnapshot {
        active_window,
        visible_windows,
        elements,
        password_rects,
    })
}

fn collect_element_rects(
    elements: &[uiautomation::UIElement],
    out: &mut Vec<(i32, i32, i32, i32)>,
) {
    for el in elements {
        push_rect_if_valid(el, out);
    }
}

fn push_rect_if_valid(el: &uiautomation::UIElement, out: &mut Vec<(i32, i32, i32, i32)>) {
    if let Ok(rect) = el.get_bounding_rectangle()
        && rect.get_width() > 2
        && rect.get_height() > 2
    {
        let tuple = (
            rect.get_left(),
            rect.get_top(),
            rect.get_right(),
            rect.get_bottom(),
        );
        if !out.contains(&tuple) {
            out.push(tuple);
        }
    }
}

fn element_center(el: &uiautomation::UIElement) -> Option<(i32, i32)> {
    let rect = el.get_bounding_rectangle().ok()?;
    let w = rect.get_width();
    let h = rect.get_height();
    if w <= 1 || h <= 1 {
        return None;
    }
    Some((rect.get_left() + w / 2, rect.get_top() + h / 2))
}

/// Invokes a UI control (button/checkbox/tab/menu) directly via Windows UI Automation
/// (`InvokePattern` / `TogglePattern` / `SelectionItemPattern`) WITHOUT moving the real mouse.
/// Calls `on_target(cx, cy)` before invoking so the Skycraft virtual arrow can glide to the button.
pub fn uia_invoke_by_name<F>(target_name: &str, mut on_target: F) -> Result<String>
where
    F: FnMut(i32, i32) -> Result<()>,
{
    let automation = UIAutomation::new().context("Falha ao inicializar UI Automation")?;
    let (window, _) = resolve_target_window(&automation)?;
    let needle = target_name.trim().to_lowercase();

    let found = automation
        .create_matcher()
        .from(window)
        .depth(9)
        .timeout(600)
        .find_all()
        .context("Falha ao buscar controles UIA")?;

    // Pass 1: exact match; Pass 2: partial `contains` fallback (if needle >= 3 chars)
    let mut partial_candidate = None;
    for el in found {
        if el.is_password().unwrap_or(true) {
            continue;
        }
        let name = el.get_name().unwrap_or_default();
        let lower = name.trim().to_lowercase();
        if lower == needle {
            if has_invoke_pattern(&el) {
                if let Some((cx, cy)) = element_center(&el) {
                    on_target(cx, cy)?;
                }
                if let Some(msg) = try_invoke_element(&el, &name)? {
                    return Ok(msg);
                }
            }
        } else if partial_candidate.is_none() && needle.len() >= 3 && lower.contains(&needle) {
            partial_candidate = Some((el, name));
        }
    }

    if let Some((el, name)) = partial_candidate
        && has_invoke_pattern(&el)
    {
        if let Some((cx, cy)) = element_center(&el) {
            on_target(cx, cy)?;
        }
        if let Some(msg) = try_invoke_element(&el, &name)? {
            return Ok(msg);
        }
    }

    Err(anyhow!(
        "Controle UIA \"{target_name}\" não encontrado ou sem Invoke/Toggle/Select"
    ))
}

fn has_invoke_pattern(el: &uiautomation::UIElement) -> bool {
    el.get_pattern::<UIInvokePattern>().is_ok()
        || el.get_pattern::<UITogglePattern>().is_ok()
        || el.get_pattern::<UISelectionItemPattern>().is_ok()
}

fn try_invoke_element(el: &uiautomation::UIElement, name: &str) -> Result<Option<String>> {
    if let Ok(inv) = el.get_pattern::<UIInvokePattern>() {
        inv.invoke()
            .map_err(|e| anyhow!("InvokePattern falhou em \"{name}\": {e}"))?;
        return Ok(Some(format!("UIA Invoke (sem mouse): \"{name}\"")));
    }
    if let Ok(tog) = el.get_pattern::<UITogglePattern>() {
        tog.toggle()
            .map_err(|e| anyhow!("TogglePattern falhou em \"{name}\": {e}"))?;
        return Ok(Some(format!("UIA Toggle (sem mouse): \"{name}\"")));
    }
    if let Ok(sel) = el.get_pattern::<UISelectionItemPattern>() {
        sel.select()
            .map_err(|e| anyhow!("SelectionItemPattern falhou em \"{name}\": {e}"))?;
        return Ok(Some(format!("UIA Select (sem mouse): \"{name}\"")));
    }
    Ok(None)
}

/// Sets text directly into a non-password input field via Windows UI Automation `ValuePattern`
/// WITHOUT moving the real mouse or touching the physical keyboard.
/// Calls `on_target(cx, cy)` before setting text so the Skycraft virtual arrow & typing bubble show.
pub fn uia_set_value_by_name<F>(target_name: &str, text: &str, mut on_target: F) -> Result<String>
where
    F: FnMut(i32, i32) -> Result<()>,
{
    let automation = UIAutomation::new().context("Falha ao inicializar UI Automation")?;
    let (window, _) = resolve_target_window(&automation)?;
    let needle = target_name.trim().to_lowercase();

    let found = automation
        .create_matcher()
        .from(window)
        .depth(9)
        .timeout(600)
        .find_all()
        .context("Falha ao buscar campos UIA")?;

    let mut partial_candidate = None;
    for el in found {
        let name = el.get_name().unwrap_or_default();
        let lower = name.trim().to_lowercase();
        if lower == needle {
            if el.is_password().unwrap_or(true) {
                return Err(anyhow!(
                    "Bloqueio de privacidade: recusado preencher campo de senha \"{name}\""
                ));
            }
            if let Ok(val) = el.get_pattern::<UIValuePattern>() {
                if let Some((cx, cy)) = element_center(&el) {
                    on_target(cx, cy)?;
                }
                val.set_value(text)
                    .map_err(|e| anyhow!("ValuePattern falhou em \"{name}\": {e}"))?;
                return Ok(format!("UIA Value (sem mouse) em \"{name}\""));
            }
        } else if partial_candidate.is_none()
            && needle.len() >= 3
            && lower.contains(&needle)
            && !el.is_password().unwrap_or(true)
        {
            partial_candidate = Some((el, name));
        }
    }

    if let Some((el, name)) = partial_candidate
        && let Ok(val) = el.get_pattern::<UIValuePattern>()
    {
        if let Some((cx, cy)) = element_center(&el) {
            on_target(cx, cy)?;
        }
        val.set_value(text)
            .map_err(|e| anyhow!("ValuePattern falhou em \"{name}\": {e}"))?;
        return Ok(format!("UIA Value (sem mouse) em \"{name}\""));
    }

    Err(anyhow!(
        "Campo UIA \"{target_name}\" não encontrado ou sem ValuePattern"
    ))
}

fn resolve_target_window(
    automation: &UIAutomation,
) -> Result<(uiautomation::UIElement, String)> {
    let focused = automation
        .get_focused_element()
        .context("Falha ao obter elemento focado")?;
    let walker = automation
        .get_control_view_walker()
        .context("Falha ao criar tree walker")?;

    let mut window = focused.clone();
    let mut current = focused;
    for _ in 0..24 {
        if let Ok(ct) = current.get_control_type()
            && ct == ControlType::Window
        {
            window = current.clone();
        }
        match walker.get_parent(&current) {
            Ok(parent) => {
                if let Ok(ct) = parent.get_control_type()
                    && ct == ControlType::Pane
                    && parent.get_name().unwrap_or_default() == "Desktop 1"
                {
                    break;
                }
                current = parent;
            }
            Err(_) => break,
        }
    }

    let mut active_window = window
        .get_name()
        .unwrap_or_else(|_| "Janela desconhecida".to_string());

    if active_window.eq_ignore_ascii_case("skycraft")
        && let Ok(root) = automation.get_root_element()
        && let Ok(mut child) = walker.get_first_child(&root)
    {
        for _ in 0..20 {
            let name = child.get_name().unwrap_or_default();
            let is_win = child
                .get_control_type()
                .map(|c| c == ControlType::Window)
                .unwrap_or(false);
            let visible = child
                .get_bounding_rectangle()
                .map(|r| r.get_width() > 200 && r.get_height() > 150)
                .unwrap_or(false);

            if is_win
                && visible
                && !name.trim().is_empty()
                && !name.eq_ignore_ascii_case("skycraft")
                && !name.eq_ignore_ascii_case("program manager")
            {
                window = child;
                active_window = name;
                break;
            }
            match walker.get_next_sibling(&child) {
                Ok(next) => child = next,
                Err(_) => break,
            }
        }
    }

    Ok((window, active_window))
}

fn is_interactive(ct: ControlType) -> bool {
    matches!(
        ct,
        ControlType::Button
            | ControlType::Edit
            | ControlType::Hyperlink
            | ControlType::MenuItem
            | ControlType::TabItem
            | ControlType::CheckBox
            | ControlType::RadioButton
            | ControlType::ComboBox
            | ControlType::ListItem
            | ControlType::TreeItem
    )
}
