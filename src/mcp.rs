//! Native Model Context Protocol (MCP) stdio server (`skycraft mcp`).
//!
//! Exposes Skycraft's fail-closed screen capture, UI Automation tree, safe desktop actions,
//! and click-through Guide Mode annotations to external agents (Antigravity, Claude Code,
//! Codex, Cursor) over JSON-RPC 2.0 on stdin/stdout — never opening the GUI orb.

use crate::app_index;
use crate::capture;
use crate::control::{self, DesktopAction};
use crate::cursor_overlay;
use crate::safety::SafetyGuard;
use crate::screen_overlay::{self, AnnotationColor};
use crate::som;
use crate::ui_tree;
use base64::Engine;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Runs the blocking JSON-RPC 2.0 MCP server over `stdin` / `stdout`.
pub fn run_stdio_server() -> anyhow::Result<()> {
    let guard = SafetyGuard::default();
    cursor_overlay::ensure_started();
    screen_overlay::ensure_started();

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let Ok(raw) = line else {
            break;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("JSON inválido: {e}") }
                });
                writeln!(out, "{err_resp}")?;
                out.flush()?;
                continue;
            }
        };

        if let Some(resp) = handle_jsonrpc_request(&req, &guard) {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }

    screen_overlay::clear();
    cursor_overlay::hide();
    Ok(())
}

/// Pure JSON-RPC 2.0 request dispatcher (unit-testable without stdio pipes).
pub fn handle_jsonrpc_request(req: &Value, guard: &SafetyGuard) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");

    // Notifications have no `id` and expect no reply
    if method.starts_with("notifications/") && id.is_none() {
        return None;
    }

    let id_val = id.unwrap_or(Value::Null);

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "skycraft-desktop",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        })),
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "tools": tool_definitions()
            }
        })),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let call_res = dispatch_tool(tool_name, &args, guard);
            Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": call_res
            }))
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": {
                "code": -32601,
                "message": format!("Método MCP não suportado: {method}")
            }
        })),
    }
}

pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "skycraft_capture_screen",
            "description": "Captura a tela principal com privacidade fail-closed (bloqueia bancos/cofres e mascara campos IsPassword em preto +6px). Opcionalmente aplica etiquetas Set-of-Marks (SoM).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_base64": { "type": "boolean", "description": "Se true, inclui o JPEG mascarado em base64 na resposta." },
                    "som": { "type": "boolean", "description": "Se true, aplica marcações numéricas Set-of-Marks no frame temporário." }
                }
            }
        },
        {
            "name": "skycraft_ui_tree",
            "description": "Inspeciona a árvore Windows UI Automation da janela ativa (sem nunca expor valores de campos de senha).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "max_elements": { "type": "integer", "description": "Máximo de elementos retornados (default 45)." }
                }
            }
        },
        {
            "name": "skycraft_list_windows",
            "description": "Lista janelas abertas não sensíveis do Windows com título e processo.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "skycraft_execute_action",
            "description": "Executa uma DesktopAction do Skycraft (click, double_click, right_click, ui_click, ui_type, type_text, hotkey, scroll, launch_app, focus_window, wait) passando pelo SafetyGuard e cursor overlay. Ações destrutivas exigem confirmed=true.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "object", "description": "Objeto DesktopAction (ex: {\"type\":\"ui_click\",\"name\":\"Salvar\"})." },
                    "confirmed": { "type": "boolean", "description": "Deve ser true para autorizar ações classificadas como arriscadas pelo SafetyGuard." }
                }
            }
        },
        {
            "name": "skycraft_annotate_screen",
            "description": "Desenha uma anotação visual click-through na tela (Modo Guia: box, arrow ou label) sem clicar nem roubar foco.",
            "inputSchema": {
                "type": "object",
                "required": ["kind"],
                "properties": {
                    "kind": { "type": "string", "enum": ["box", "arrow", "label"] },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "width": { "type": "integer" },
                    "height": { "type": "integer" },
                    "from_x": { "type": "integer" },
                    "from_y": { "type": "integer" },
                    "to_x": { "type": "integer" },
                    "to_y": { "type": "integer" },
                    "label": { "type": "string" },
                    "text": { "type": "string" },
                    "color": { "type": "string", "enum": ["cyan", "amber", "green", "coral"] },
                    "ttl_ms": { "type": "integer" }
                }
            }
        },
        {
            "name": "skycraft_clear_annotations",
            "description": "Remove todas as anotações visuais ativas do Modo Guia na tela.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

fn tool_ok(payload: Value) -> Value {
    json!({
        "isError": false,
        "content": [
            {
                "type": "text",
                "text": serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
            }
        ]
    })
}

fn tool_err(message: impl Into<String>) -> Value {
    json!({
        "isError": true,
        "content": [
            {
                "type": "text",
                "text": message.into()
            }
        ]
    })
}

fn dispatch_tool(name: &str, args: &Value, guard: &SafetyGuard) -> Value {
    match name {
        "skycraft_capture_screen" => handle_capture_screen(args, guard),
        "skycraft_ui_tree" => handle_ui_tree(args, guard),
        "skycraft_list_windows" => {
            let windows: Vec<Value> = app_index::list_open_windows(guard)
                .into_iter()
                .map(|w| json!({ "title": w.title, "process": w.process_name }))
                .collect();
            tool_ok(json!({ "windows": windows }))
        }
        "skycraft_execute_action" => handle_execute_action(args, guard),
        "skycraft_annotate_screen" => handle_annotate_screen(args),
        "skycraft_clear_annotations" => {
            screen_overlay::clear();
            tool_ok(json!({ "cleared": true }))
        }
        other => tool_err(format!("Ferramenta MCP desconhecida: {other}")),
    }
}

fn handle_capture_screen(args: &Value, guard: &SafetyGuard) -> Value {
    let include_b64 = args
        .get("include_base64")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let enable_som = args.get("som").and_then(|v| v.as_bool()).unwrap_or(false);

    // Fail-closed privacy: UIA inspection MUST succeed before any screen capture
    let ui_snapshot = match ui_tree::snapshot_active_ui(45) {
        Ok(s) => s,
        Err(e) => {
            return tool_err(format!(
                "Privacidade (fail-closed): captura bloqueada porque a inspeção UIA falhou ({e})."
            ));
        }
    };

    if guard.is_sensitive_window(&ui_snapshot.active_window) {
        return tool_err(format!(
            "Privacidade (fail-closed): janela sensível bloqueada (\"{}\").",
            ui_snapshot.active_window
        ));
    }
    if let Some(sens) = ui_snapshot
        .visible_windows
        .iter()
        .find(|t| guard.is_sensitive_window(t))
    {
        return tool_err(format!(
            "Privacidade (fail-closed): janela sensível visível na tela (\"{sens}\")."
        ));
    }

    let som_nodes = if enable_som {
        Some(ui_snapshot.elements.as_slice())
    } else {
        None
    };

    match capture::capture_primary_screen_with_som(&ui_snapshot.password_rects, som_nodes) {
        Ok((frame, som_res)) => {
            let mut resp = json!({
                "path": frame.path.display().to_string(),
                "screen_width": frame.screen_width,
                "screen_height": frame.screen_height,
                "active_window": ui_snapshot.active_window,
                "masked_password_fields": ui_snapshot.password_rects.len(),
                "elements_count": ui_snapshot.elements.len(),
                "som_marks": som_res.marks,
            });
            if include_b64 && let Ok(bytes) = std::fs::read(&frame.path) {
                resp["image_base64_jpeg"] =
                    json!(base64::engine::general_purpose::STANDARD.encode(bytes));
            }
            tool_ok(resp)
        }
        Err(e) => tool_err(format!("Falha ao capturar tela: {e}")),
    }
}

fn handle_ui_tree(args: &Value, guard: &SafetyGuard) -> Value {
    let max_el = args
        .get("max_elements")
        .and_then(|v| v.as_u64())
        .unwrap_or(45)
        .clamp(1, 120) as usize;

    match ui_tree::snapshot_active_ui(max_el) {
        Ok(snap) => {
            if guard.is_sensitive_window(&snap.active_window) {
                return tool_err(format!(
                    "Privacidade (fail-closed): janela sensível bloqueada (\"{}\").",
                    snap.active_window
                ));
            }
            let is_web = som::is_web_or_electron_window(&snap.active_window, "");
            tool_ok(json!({
                "active_window": snap.active_window,
                "is_web_or_electron": is_web,
                "masked_password_fields": snap.password_rects.len(),
                "elements": snap.elements
            }))
        }
        Err(e) => tool_err(format!("Falha ao inspecionar árvore UIA: {e}")),
    }
}

fn handle_execute_action(args: &Value, guard: &SafetyGuard) -> Value {
    let Some(action_val) = args.get("action") else {
        return tool_err("Parâmetro obrigatório 'action' ausente.");
    };
    let action: DesktopAction = match serde_json::from_value(action_val.clone()) {
        Ok(a) => a,
        Err(e) => return tool_err(format!("DesktopAction inválida: {e}")),
    };
    let confirmed = args
        .get("confirmed")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if let Some(risk) = guard.detect_risky_action(&action)
        && !confirmed
    {
        return tool_err(format!(
            "Ação bloqueada pelo SafetyGuard (requer confirmed=true): {risk}"
        ));
    }

    let bounds = Some((1, 1)); // triggers virtual_screen_bounds validation in control.rs
    match control::execute_action(&action, guard, bounds, None) {
        Ok(summary) => tool_ok(json!({ "ok": true, "summary": summary })),
        Err(e) => tool_err(format!("Falha ao executar ação: {e}")),
    }
}

fn handle_annotate_screen(args: &Value) -> Value {
    let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    let color = AnnotationColor::from_name(args.get("color").and_then(|v| v.as_str()));
    let ttl_ms = args.get("ttl_ms").and_then(|v| v.as_u64());
    let label = args
        .get("label")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    match kind {
        "box" => {
            let Some(x) = args.get("x").and_then(|v| v.as_i64()).map(|v| v as i32) else {
                return tool_err("Parâmetro 'x' obrigatório para kind='box'.");
            };
            let Some(y) = args.get("y").and_then(|v| v.as_i64()).map(|v| v as i32) else {
                return tool_err("Parâmetro 'y' obrigatório para kind='box'.");
            };
            let w = args.get("width").and_then(|v| v.as_i64()).unwrap_or(140) as i32;
            let h = args.get("height").and_then(|v| v.as_i64()).unwrap_or(48) as i32;
            screen_overlay::add_box(x, y, w, h, label, color, ttl_ms);
            tool_ok(json!({ "annotated": "box", "x": x, "y": y, "width": w, "height": h }))
        }
        "arrow" => {
            let Some(fx) = args.get("from_x").and_then(|v| v.as_i64()).map(|v| v as i32) else {
                return tool_err("Parâmetro 'from_x' obrigatório para kind='arrow'.");
            };
            let Some(fy) = args.get("from_y").and_then(|v| v.as_i64()).map(|v| v as i32) else {
                return tool_err("Parâmetro 'from_y' obrigatório para kind='arrow'.");
            };
            let Some(tx) = args.get("to_x").and_then(|v| v.as_i64()).map(|v| v as i32) else {
                return tool_err("Parâmetro 'to_x' obrigatório para kind='arrow'.");
            };
            let Some(ty) = args.get("to_y").and_then(|v| v.as_i64()).map(|v| v as i32) else {
                return tool_err("Parâmetro 'to_y' obrigatório para kind='arrow'.");
            };
            screen_overlay::add_arrow(fx, fy, tx, ty, label, color, ttl_ms);
            tool_ok(json!({ "annotated": "arrow", "from": [fx, fy], "to": [tx, ty] }))
        }
        "label" => {
            let Some(x) = args.get("x").and_then(|v| v.as_i64()).map(|v| v as i32) else {
                return tool_err("Parâmetro 'x' obrigatório para kind='label'.");
            };
            let Some(y) = args.get("y").and_then(|v| v.as_i64()).map(|v| v as i32) else {
                return tool_err("Parâmetro 'y' obrigatório para kind='label'.");
            };
            let text = args
                .get("text")
                .or_else(|| args.get("label"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if text.trim().is_empty() {
                return tool_err("Parâmetro 'text' obrigatório para kind='label'.");
            }
            screen_overlay::add_label(x, y, text.clone(), color, ttl_ms);
            tool_ok(json!({ "annotated": "label", "x": x, "y": y, "text": text }))
        }
        other => tool_err(format!(
            "Tipo de anotação inválido '{other}'. Use 'box', 'arrow' ou 'label'."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_initialize_and_tools_list_return_valid_jsonrpc() {
        let guard = SafetyGuard::default();

        let init = handle_jsonrpc_request(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            &guard,
        )
        .unwrap();
        assert_eq!(init["id"], 1);
        assert_eq!(init["result"]["serverInfo"]["name"], "skycraft-desktop");

        let list = handle_jsonrpc_request(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            &guard,
        )
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 6);
    }

    #[test]
    fn mcp_blocks_risky_desktop_action_without_explicit_confirmation() {
        let guard = SafetyGuard::default();
        let resp = handle_jsonrpc_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {
                    "name": "skycraft_execute_action",
                    "arguments": {
                        "action": { "type": "hotkey", "keys": ["alt", "f4"] }
                    }
                }
            }),
            &guard,
        )
        .unwrap();
        assert_eq!(resp["result"]["isError"], true);
        let msg = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(msg.contains("SafetyGuard") && msg.contains("confirmed=true"));
    }

    #[test]
    fn mcp_notifications_produce_no_response() {
        let guard = SafetyGuard::default();
        let resp = handle_jsonrpc_request(
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            &guard,
        );
        assert!(resp.is_none());
    }
}
