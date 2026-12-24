//! Native Chrome/Edge DevTools Protocol (CDP) bridge for 50ms real-DOM reading,
//! exact element clicking, and rich-editor typing (LinkedIn, YouTube, Gmail, forms)
//! inside the user's real visible browser — 100% pure Rust, zero extra dependencies.

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

const DEFAULT_CDP_PORT: u16 = 9222;

#[derive(Debug, Clone, Deserialize)]
pub struct CdpTarget {
    #[cfg_attr(not(test), allow(dead_code))]
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", default)]
    pub target_type: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    pub ws_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CdpDomElement {
    pub id: usize,
    pub tag: String,
    #[serde(default)]
    pub role: String,
    pub label: String,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
}

#[derive(Debug, Clone, Default)]
pub struct CdpPageSnapshot {
    pub tab_title: String,
    pub tab_url: String,
    pub ws_url: String,
    pub elements: Vec<CdpDomElement>,
}

impl CdpPageSnapshot {
    pub fn resolve(&self, id: usize) -> Option<&CdpDomElement> {
        self.elements.iter().find(|e| e.id == id)
    }

    pub fn prompt_table(&self) -> String {
        if self.elements.is_empty() {
            return String::new();
        }
        let header = format!("Aba CDP ativa: \"{}\" ({})\n", self.tab_title, self.tab_url);
        let rows: Vec<String> = self
            .elements
            .iter()
            .map(|e| {
                let kind = if e.role.is_empty() {
                    e.tag.as_str()
                } else {
                    e.role.as_str()
                };
                format!("[{}] {} ({}) em ({}, {})", e.id, e.label, kind, e.x, e.y)
            })
            .collect();
        format!("{header}{}", rows.join("\n"))
    }
}

pub fn cdp_port() -> u16 {
    std::env::var("SKYCRAFT_CDP_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_CDP_PORT)
}

/// Returns true only for Chromium-based browsers that expose the DevTools Protocol (CDP),
/// preventing background Chrome CDP tabs from leaking into Firefox or Electron prompts.
pub fn is_chromium_process(process_name: &str) -> bool {
    let lower = process_name.trim().to_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    matches!(
        stem,
        "chrome" | "msedge" | "brave" | "chromium" | "opera" | "vivaldi" | "arc"
    )
}

/// Fast non-blocking probe (< 40ms) to check if a local Chromium browser exposes CDP.
pub fn is_cdp_available() -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], cdp_port()).into();
    TcpStream::connect_timeout(&addr, Duration::from_millis(40)).is_ok()
}

/// Lists open `page` targets from the local CDP endpoint (`/json/list`).
pub fn list_page_targets() -> Result<Vec<CdpTarget>> {
    let port = cdp_port();
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(120))
        .with_context(|| format!("Navegador CDP não encontrado na porta {port}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(600)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));

    // Use HTTP/1.0 so Chromium never wraps `/json/list` in `Transfer-Encoding: chunked`
    let req = format!(
        "GET /json/list HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .ok_or_else(|| anyhow!("Resposta HTTP inválida do CDP"))?;

    parse_targets_json(body)
}

pub fn parse_targets_json(body: &str) -> Result<Vec<CdpTarget>> {
    let all: Vec<CdpTarget> =
        serde_json::from_str(body.trim()).context("Falha ao decodificar JSON de abas CDP")?;
    Ok(all
        .into_iter()
        .filter(|t| t.target_type == "page" && !t.ws_url.is_empty())
        .collect())
}

/// Picks the CDP page target best matching the foreground Windows browser title.
pub fn pick_best_target<'a>(targets: &'a [CdpTarget], window_title: &str) -> Option<&'a CdpTarget> {
    if targets.is_empty() {
        return None;
    }
    let norm_win = window_title.trim().to_lowercase();
    if !norm_win.is_empty()
        && let Some(exact) = targets.iter().find(|t| {
            let tt = t.title.trim().to_lowercase();
            !tt.is_empty() && norm_win.contains(&tt)
        })
    {
        return Some(exact);
    }
    targets
        .iter()
        .find(|t| !t.url.starts_with("devtools://") && !t.url.starts_with("chrome-extension://"))
        .or_else(|| targets.first())
}

/// Reads visible interactive DOM elements from the active browser tab via CDP (~40ms),
/// stamping `data-skycraft-id` on each safe element and strictly skipping password inputs.
pub fn snapshot_active_page_dom(window_title: &str, max_elements: usize) -> Option<CdpPageSnapshot> {
    if !is_cdp_available() {
        return None;
    }
    let targets = list_page_targets().ok()?;
    let target = pick_best_target(&targets, window_title)?;

    let js = format!(
        r#"(function() {{
            const limit = {max_elements};
            // Clear stale IDs from previous turns so querySelector never clicks an old scrolled element
            document.querySelectorAll('[data-skycraft-id]').forEach(e => e.removeAttribute('data-skycraft-id'));
            const sels = 'a[href], button, input:not([type="password"]), textarea, select, [contenteditable="true"], [role="button"], [role="link"], [role="textbox"], [role="menuitem"], [role="tab"], [role="checkbox"], [role="switch"]';
            const nodes = Array.from(document.querySelectorAll(sels));
            const vw = window.innerWidth || 1280;
            const vh = window.innerHeight || 720;
            const out = [];
            let idx = 1;
            for (const el of nodes) {{
                if (out.length >= limit) break;
                if (el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'password') continue;
                const r = el.getBoundingClientRect();
                if (!r || r.width < 6 || r.height < 6) continue;
                if (r.bottom < 0 || r.top > vh || r.right < 0 || r.left > vw) continue;
                const style = window.getComputedStyle(el);
                if (!style || style.visibility === 'hidden' || style.display === 'none' || parseFloat(style.opacity || '1') < 0.05) continue;
                const rawLabel = (
                    el.getAttribute('aria-label') ||
                    el.getAttribute('placeholder') ||
                    el.getAttribute('title') ||
                    el.innerText ||
                    el.textContent ||
                    el.value ||
                    ''
                ).replace(/\s+/g, ' ').trim();
                if (!rawLabel && el.tagName !== 'INPUT' && el.tagName !== 'TEXTAREA' && el.getAttribute('contenteditable') !== 'true') continue;
                const label = (rawLabel || el.tagName.toLowerCase()).slice(0, 72);
                el.setAttribute('data-skycraft-id', String(idx));
                out.push({{
                    id: idx,
                    tag: el.tagName.toLowerCase(),
                    role: el.getAttribute('role') || '',
                    label: label,
                    x: Math.round(r.left + r.width / 2),
                    y: Math.round(r.top + r.height / 2)
                }});
                idx++;
            }}
            return JSON.stringify(out);
        }})()"#
    );

    let val = cdp_eval_string(&target.ws_url, &js).ok()?;
    let elements: Vec<CdpDomElement> = serde_json::from_str(&val).ok()?;
    Some(CdpPageSnapshot {
        tab_title: target.title.clone(),
        tab_url: target.url.clone(),
        ws_url: target.ws_url.clone(),
        elements,
    })
}

/// Clicks an element tagged with `data-skycraft-id="{id}"` directly inside the live browser DOM.
pub fn click_element(ws_url: &str, id: usize) -> Result<String> {
    let js = format!(
        r#"(function() {{
            const el = document.querySelector('[data-skycraft-id="{id}"]');
            if (!el) return 'ERR:Elemento [{id}] não encontrado no DOM atual';
            if (el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'password') return 'ERR:Bloqueado campo de senha';
            el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
            if (typeof el.focus === 'function') el.focus();
            el.click();
            const txt = (el.getAttribute('aria-label') || el.innerText || el.tagName).replace(/\s+/g, ' ').trim().slice(0, 48);
            return 'OK:' + txt;
        }})()"#
    );
    let out = cdp_eval_string(ws_url, &js)?;
    if let Some(err) = out.strip_prefix("ERR:") {
        return Err(anyhow!("{err}"));
    }
    let label = out.strip_prefix("OK:").unwrap_or(&out);
    Ok(format!("CDP Clique [{id}] \"{label}\""))
}

/// Focuses and types text (including multi-line UTF-8 Portuguese posts/forms) directly into
/// a tagged DOM element (`input`, `textarea`, or `contenteditable` like LinkedIn/Gmail/X).
pub fn type_into_element(ws_url: &str, id: usize, text: &str, press_enter: bool) -> Result<String> {
    let text_json = serde_json::to_string(text)?;
    let js = format!(
        r#"(function() {{
            const el = document.querySelector('[data-skycraft-id="{id}"]');
            if (!el) return 'ERR:Campo [{id}] não encontrado no DOM atual';
            if (el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'password') return 'ERR:Bloqueio de privacidade em campo de senha';
            const value = {text_json};
            el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
            el.focus();
            if (el.isContentEditable || el.getAttribute('contenteditable') === 'true') {{
                try {{
                    document.execCommand('selectAll', false, null);
                    if (!document.execCommand('insertText', false, value)) {{
                        el.innerText = value;
                    }}
                }} catch (_) {{
                    el.innerText = value;
                }}
                el.dispatchEvent(new InputEvent('input', {{ bubbles: true, data: value, inputType: 'insertText' }}));
            }} else {{
                const proto = el.tagName === 'TEXTAREA' ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
                const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
                if (setter) setter.call(el, value); else el.value = value;
                el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                el.dispatchEvent(new Event('change', {{ bubbles: true }}));
            }}
            if ({enter}) {{
                el.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter', code: 'Enter', keyCode: 13, bubbles: true }}));
                el.dispatchEvent(new KeyboardEvent('keyup', {{ key: 'Enter', code: 'Enter', keyCode: 13, bubbles: true }}));
                if (el.form && typeof el.form.requestSubmit === 'function') {{
                    try {{ el.form.requestSubmit(); }} catch (_) {{}}
                }}
            }}
            return 'OK';
        }})()"#,
        enter = if press_enter { "true" } else { "false" }
    );
    let out = cdp_eval_string(ws_url, &js)?;
    if let Some(err) = out.strip_prefix("ERR:") {
        return Err(anyhow!("{err}"));
    }
    let preview: String = text.chars().take(36).collect();
    Ok(format!("CDP Digitado em [{id}]: \"{preview}\""))
}

/// Navigates the active browser tab directly to `url` via `Page.navigate`.
pub fn navigate_active_tab(ws_url: &str, url: &str) -> Result<String> {
    let _ = cdp_command(ws_url, "Page.navigate", json!({ "url": url }))?;
    Ok(format!("CDP Navegado para: {url}"))
}

/// Launches Chrome, Edge, or Brave with `--remote-debugging-port=9222` and a persistent user profile
/// under `%LOCALAPPDATA%\skycraft\cdp-profile` so sessions (LinkedIn, YouTube, Gmail) stay signed in.
pub fn launch_browser_with_cdp() -> Result<String> {
    let port = cdp_port();
    let candidates: &[(&str, &str)] = &[
        (
            "Google Chrome",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        ),
        (
            "Google Chrome",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ),
        (
            "Microsoft Edge",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        ),
        (
            "Microsoft Edge",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        ),
        (
            "Brave",
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
        ),
    ];

    let found = candidates
        .iter()
        .find(|(_, p)| std::path::Path::new(p).exists())
        .map(|(name, p)| (*name, PathBuf::from(p)))
        .or_else(|| {
            ["chrome", "msedge", "brave"]
                .iter()
                .find_map(|bin| which::which(bin).ok().map(|p| (*bin, p)))
        })
        .ok_or_else(|| anyhow!("Nenhum navegador Chromium (Chrome/Edge/Brave) encontrado"))?;

    let profile_dir = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("skycraft")
        .join("cdp-profile");
    let _ = std::fs::create_dir_all(&profile_dir);

    std::process::Command::new(&found.1)
        .arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--no-first-run")
        .spawn()
        .with_context(|| format!("Falha ao iniciar {} com CDP", found.0))?;

    Ok(format!(
        "{} iniciado com CDP na porta {port} (DOM rápido ativo).",
        found.0
    ))
}

fn cdp_eval_string(ws_url: &str, expression: &str) -> Result<String> {
    let res = cdp_command(
        ws_url,
        "Runtime.evaluate",
        json!({
            "expression": expression,
            "returnByValue": true,
            "awaitPromise": false
        }),
    )?;
    if let Some(exc) = res.get("exceptionDetails") {
        return Err(anyhow!("Erro JS no CDP: {exc}"));
    }
    res.get("result")
        .and_then(|r| r.get("value"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow!("CDP Runtime.evaluate não retornou string"))
}

fn cdp_command(ws_url: &str, method: &str, params: Value) -> Result<Value> {
    let (host_port, path) = parse_ws_url(ws_url)?;
    let mut stream = TcpStream::connect(&host_port)
        .with_context(|| format!("Falha ao conectar WebSocket CDP em {host_port}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(2500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1000)));

    let key = base64::engine::general_purpose::STANDARD.encode(b"skycraft-cdp-key");
    let handshake = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(handshake.as_bytes())?;

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut status_line = String::new();
    reader.read_line(&mut status_line)?;
    if !status_line.contains("101") {
        return Err(anyhow!(
            "Handshake WebSocket CDP recusado: {}",
            status_line.trim()
        ));
    }
    loop {
        let mut hdr = String::new();
        let n = reader.read_line(&mut hdr)?;
        if n == 0 || hdr == "\r\n" || hdr == "\n" {
            break;
        }
    }

    let payload = serde_json::to_string(&json!({
        "id": 1,
        "method": method,
        "params": params
    }))?;
    let frame = encode_ws_client_text_frame(payload.as_bytes());
    stream.write_all(&frame)?;
    stream.flush()?;

    let mut assembled = Vec::new();
    let mut in_text_msg = false;

    for _ in 0..128 {
        let (fin, opcode, data) = read_ws_server_frame(&mut reader)?;
        if opcode == 0x8 {
            return Err(anyhow!("Conexão WebSocket CDP fechada pelo navegador"));
        }
        if opcode == 0x9 {
            // Ping -> reply with masked Pong (RFC 6455 allows control frames mid-fragment)
            let pong = encode_ws_client_frame(0xA, &data);
            let _ = stream.write_all(&pong);
            continue;
        }
        if opcode == 0xA {
            continue;
        }

        let complete_msg: Vec<u8> = match opcode {
            0x1 => {
                if fin {
                    in_text_msg = false;
                    assembled.clear();
                    data
                } else {
                    assembled.clear();
                    assembled.extend_from_slice(&data);
                    in_text_msg = true;
                    continue;
                }
            }
            0x0 if in_text_msg => {
                if assembled.len().saturating_add(data.len()) <= 8 * 1024 * 1024 {
                    assembled.extend_from_slice(&data);
                }
                if !fin {
                    continue;
                }
                in_text_msg = false;
                std::mem::take(&mut assembled)
            }
            _ => continue,
        };

        let Ok(val) = serde_json::from_slice::<Value>(&complete_msg) else {
            continue;
        };
        if val.get("id").and_then(|v| v.as_u64()) == Some(1) {
            if let Some(err) = val.get("error") {
                return Err(anyhow!("Erro CDP ({method}): {err}"));
            }
            return Ok(val.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    Err(anyhow!("Timeout aguardando resposta CDP para {method}"))
}

fn parse_ws_url(ws_url: &str) -> Result<(String, String)> {
    let rest = ws_url
        .strip_prefix("ws://")
        .ok_or_else(|| anyhow!("URL WebSocket CDP inválida: {ws_url}"))?;
    let (host_port, path_tail) = rest
        .split_once('/')
        .ok_or_else(|| anyhow!("Caminho ausente na URL WebSocket CDP: {ws_url}"))?;
    Ok((host_port.to_string(), format!("/{path_tail}")))
}

fn encode_ws_client_text_frame(payload: &[u8]) -> Vec<u8> {
    encode_ws_client_frame(0x1, payload)
}

fn encode_ws_client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mask = [0x53u8, 0x4Bu8, 0x59u8, 0x43u8]; // "SKYC"
    let len = payload.len();
    let mut out = Vec::with_capacity(len + 14);
    out.push(0x80 | (opcode & 0x0F));
    if len < 126 {
        out.push(0x80 | (len as u8));
    } else if len <= u16::MAX as usize {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        out.push(b ^ mask[i % 4]);
    }
    out
}

fn read_ws_server_frame<R: Read>(reader: &mut R) -> Result<(bool, u8, Vec<u8>)> {
    let mut hdr = [0u8; 2];
    reader.read_exact(&mut hdr)?;
    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let len_code = (hdr[1] & 0x7F) as u64;
    let payload_len: usize = match len_code {
        0..=125 => len_code as usize,
        126 => {
            let mut ext = [0u8; 2];
            reader.read_exact(&mut ext)?;
            u16::from_be_bytes(ext) as usize
        }
        _ => {
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext)?;
            u64::from_be_bytes(ext).min(8 * 1024 * 1024) as usize
        }
    };
    let mask_key = if masked {
        let mut m = [0u8; 4];
        reader.read_exact(&mut m)?;
        Some(m)
    } else {
        None
    };
    let mut data = vec![0u8; payload_len];
    reader.read_exact(&mut data)?;
    if let Some(m) = mask_key {
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= m[i % 4];
        }
    }
    Ok((fin, opcode, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_cdp_targets_and_matches_active_window_title() {
        let sample = r#"[
            {"id":"1","type":"background_page","title":"ext","url":"chrome-extension://x","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/1"},
            {"id":"2","type":"page","title":"Feed | LinkedIn","url":"https://www.linkedin.com/feed/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/2"},
            {"id":"3","type":"page","title":"YouTube","url":"https://www.youtube.com/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/3"}
        ]"#;
        let targets = parse_targets_json(sample).expect("valid targets json");
        assert_eq!(targets.len(), 2);
        let picked = pick_best_target(&targets, "Feed | LinkedIn - Google Chrome").unwrap();
        assert_eq!(picked.id, "2");
        let fallback = pick_best_target(&targets, "Outra Janela").unwrap();
        assert_eq!(fallback.id, "2");
    }

    #[test]
    fn websocket_frame_encode_and_decode_roundtrip() {
        let msg = b"{\"id\":1,\"result\":{\"ok\":true}}";
        let encoded = encode_ws_client_text_frame(msg);
        let mut cursor = Cursor::new(encoded);
        let (fin, opcode, decoded) = read_ws_server_frame(&mut cursor).expect("frame decode");
        assert!(fin);
        assert_eq!(opcode, 0x1);
        assert_eq!(decoded, msg);
    }

    #[test]
    fn websocket_fragmented_frames_report_fin_and_continuation_and_chromium_filter_works() {
        // Frame 1: FIN=0, opcode=0x1 (text start), payload = "{\"id\":1,"
        let p1 = b"{\"id\":1,";
        // Frame 2: FIN=1, opcode=0x0 (continuation), payload = "\"result\":{}}"
        let p2 = b"\"result\":{}}";
        let mut stream_bytes = Vec::new();
        stream_bytes.push(0x01); // FIN=0, opcode=1
        stream_bytes.push(p1.len() as u8);
        stream_bytes.extend_from_slice(p1);
        stream_bytes.push(0x80); // FIN=1, opcode=0 (continuation)
        stream_bytes.push(p2.len() as u8);
        stream_bytes.extend_from_slice(p2);

        let mut cursor = Cursor::new(stream_bytes);
        let (fin1, op1, d1) = read_ws_server_frame(&mut cursor).unwrap();
        let (fin2, op2, d2) = read_ws_server_frame(&mut cursor).unwrap();
        assert!(!fin1 && op1 == 0x1);
        assert!(fin2 && op2 == 0x0);
        let full = [d1, d2].concat();
        let val: Value = serde_json::from_slice(&full).unwrap();
        assert_eq!(val["id"], 1);

        assert!(is_chromium_process("chrome.exe"));
        assert!(is_chromium_process("msedge.exe"));
        assert!(!is_chromium_process("firefox.exe"));
        assert!(!is_chromium_process("Code.exe"));
    }
}
