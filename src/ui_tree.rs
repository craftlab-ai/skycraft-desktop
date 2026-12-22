use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use uiautomation::UIAutomation;
use uiautomation::controls::ControlType;
use uiautomation::patterns::{
    UIInvokePattern, UISelectionItemPattern, UITogglePattern, UIValuePattern,
};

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
    pub elements: Vec<UiNode>,
    /// Screen-space bounding boxes `(left, top, right, bottom)` of detected password inputs
    /// so `capture.rs` paints solid black rectangles over them before encoding JPEG.
    #[serde(skip)]
    pub password_rects: Vec<(i32, i32, i32, i32)>,
}

/// Inspects the active non-Skycraft top-level window via Windows UI Automation.
/// Collects interactive elements AND password field bounds (fail-closed privacy).
pub fn snapshot_active_ui(max_elements: usize) -> Result<UiSnapshot> {
    let automation = UIAutomation::new().context("Falha ao inicializar Windows UI Automation")?;
    let (window, active_window) = resolve_target_window(&automation)?;

    let mut elements = Vec::new();
    let mut password_rects = Vec::new();
    let matcher = automation
        .create_matcher()
        .from(window)
        .depth(6)
        .timeout(400);

    if let Ok(found) = matcher.find_all() {
        for el in found {
            // Fail-closed password detection: mask bounds and never expose password fields
            if el.is_password().unwrap_or(false) {
                if let Ok(rect) = el.get_bounding_rectangle()
                    && rect.get_width() > 2
                    && rect.get_height() > 2
                {
                    password_rects.push((
                        rect.get_left(),
                        rect.get_top(),
                        rect.get_right(),
                        rect.get_bottom(),
                    ));
                }
                continue;
            }

            if elements.len() >= max_elements {
                continue;
            }

            let Ok(ct) = el.get_control_type() else {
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
            if cx < 0 || cy < 0 {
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
        elements,
        password_rects,
    })
}

/// Invokes a UI control (button/checkbox/tab/menu) directly via Windows UI Automation
/// (`InvokePattern` / `TogglePattern` / `SelectionItemPattern`) WITHOUT moving the mouse.
pub fn uia_invoke_by_name(target_name: &str) -> Result<String> {
    let automation = UIAutomation::new().context("Falha ao inicializar UI Automation")?;
    let (window, _) = resolve_target_window(&automation)?;
    let needle = target_name.trim().to_lowercase();

    let found = automation
        .create_matcher()
        .from(window)
        .depth(7)
        .timeout(500)
        .find_all()
        .context("Falha ao buscar controles UIA")?;

    // Pass 1: exact match; Pass 2: partial `contains` fallback (if needle >= 3 chars)
    let mut partial_candidate = None;
    for el in found {
        if el.is_password().unwrap_or(false) {
            continue;
        }
        let name = el.get_name().unwrap_or_default();
        let lower = name.trim().to_lowercase();
        if lower == needle {
            if let Some(msg) = try_invoke_element(&el, &name)? {
                return Ok(msg);
            }
        } else if partial_candidate.is_none() && needle.len() >= 3 && lower.contains(&needle) {
            partial_candidate = Some((el, name));
        }
    }

    if let Some((el, name)) = partial_candidate
        && let Some(msg) = try_invoke_element(&el, &name)?
    {
        return Ok(msg);
    }

    Err(anyhow!(
        "Controle UIA \"{target_name}\" não encontrado ou sem Invoke/Toggle/Select"
    ))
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
/// WITHOUT moving the mouse or touching the physical keyboard.
pub fn uia_set_value_by_name(target_name: &str, text: &str) -> Result<String> {
    let automation = UIAutomation::new().context("Falha ao inicializar UI Automation")?;
    let (window, _) = resolve_target_window(&automation)?;
    let needle = target_name.trim().to_lowercase();

    let found = automation
        .create_matcher()
        .from(window)
        .depth(7)
        .timeout(500)
        .find_all()
        .context("Falha ao buscar campos UIA")?;

    let mut partial_candidate = None;
    for el in found {
        let name = el.get_name().unwrap_or_default();
        let lower = name.trim().to_lowercase();
        if lower == needle {
            if el.is_password().unwrap_or(false) {
                return Err(anyhow!(
                    "Bloqueio de privacidade: recusado preencher campo de senha \"{name}\""
                ));
            }
            if let Ok(val) = el.get_pattern::<UIValuePattern>() {
                val.set_value(text)
                    .map_err(|e| anyhow!("ValuePattern falhou em \"{name}\": {e}"))?;
                return Ok(format!("UIA Value (sem mouse) em \"{name}\""));
            }
        } else if partial_candidate.is_none()
            && needle.len() >= 3
            && lower.contains(&needle)
            && !el.is_password().unwrap_or(false)
        {
            partial_candidate = Some((el, name));
        }
    }

    if let Some((el, name)) = partial_candidate
        && let Ok(val) = el.get_pattern::<UIValuePattern>()
    {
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
