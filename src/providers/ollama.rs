//! 100% local multimodal LLM provider supporting Ollama (`/api/chat`) and OpenAI-compatible
//! local servers such as LM Studio (`/v1/chat/completions`) — zero API keys, zero cloud cost.

use crate::safety::SafetyGuard;
use anyhow::{Context, Result, anyhow};
use base64::Engine;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use tokio::time::{Duration, timeout};

const DEFAULT_LOCAL_URL: &str = "http://127.0.0.1:11434";
const DEFAULT_LOCAL_MODEL: &str = "qwen2.5vl:7b";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalApiFlavor {
    OllamaNative,
    OpenAiCompatible,
}

#[derive(Debug, Clone)]
pub struct LocalProviderConfig {
    pub base_url: String,
    pub model: String,
}

static CONFIG: OnceLock<Mutex<LocalProviderConfig>> = OnceLock::new();

fn config_lock() -> &'static Mutex<LocalProviderConfig> {
    CONFIG.get_or_init(|| {
        let base_url = std::env::var("SKYCRAFT_LOCAL_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_LOCAL_URL.to_string());
        let model = std::env::var("SKYCRAFT_LOCAL_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_LOCAL_MODEL.to_string());
        Mutex::new(LocalProviderConfig { base_url, model })
    })
}

pub fn current_config() -> LocalProviderConfig {
    config_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub fn detect_api_flavor(base_url: &str) -> LocalApiFlavor {
    let lower = base_url.trim().trim_end_matches('/').to_lowercase();
    if lower.ends_with("/v1")
        || lower.ends_with("/v1/chat/completions")
        || lower.contains(":1234")
    {
        LocalApiFlavor::OpenAiCompatible
    } else {
        LocalApiFlavor::OllamaNative
    }
}

pub fn build_endpoint_url(base_url: &str) -> (String, LocalApiFlavor) {
    let trimmed = base_url.trim().trim_end_matches('/');
    let flavor = detect_api_flavor(trimmed);
    let url = match flavor {
        LocalApiFlavor::OllamaNative => {
            if trimmed.ends_with("/api/chat") {
                trimmed.to_string()
            } else {
                format!("{trimmed}/api/chat")
            }
        }
        LocalApiFlavor::OpenAiCompatible => {
            if trimmed.ends_with("/chat/completions") {
                trimmed.to_string()
            } else if trimmed.ends_with("/v1") {
                format!("{trimmed}/chat/completions")
            } else {
                format!("{trimmed}/v1/chat/completions")
            }
        }
    };
    (url, flavor)
}

/// Fast non-blocking TCP probe (120ms) to check if Ollama / LM Studio is listening locally.
pub fn is_local_server_reachable() -> bool {
    let cfg = current_config();
    let Some(host_port) = extract_host_port(&cfg.base_url) else {
        return false;
    };
    use std::net::{TcpStream, ToSocketAddrs};
    let Ok(mut addrs) = host_port.to_socket_addrs() else {
        return false;
    };
    let Some(addr) = addrs.next() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok()
}

pub fn extract_host_port(url: &str) -> Option<String> {
    let without_scheme = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("https://"))
        .unwrap_or(url.trim());
    let host_port = without_scheme.split('/').next()?;
    if host_port.is_empty() {
        return None;
    }
    if host_port.contains(':') {
        Some(host_port.to_string())
    } else {
        Some(format!("{host_port}:80"))
    }
}

pub fn build_request_body(
    flavor: &LocalApiFlavor,
    model: &str,
    prompt: &str,
    image_b64: Option<&str>,
) -> Value {
    match flavor {
        LocalApiFlavor::OllamaNative => {
            let mut msg = json!({
                "role": "user",
                "content": prompt,
            });
            if let Some(b64) = image_b64 {
                msg["images"] = json!([b64]);
            }
            json!({
                "model": model,
                "stream": false,
                "format": "json",
                "messages": [msg],
                "options": {
                    "temperature": 0.1
                }
            })
        }
        LocalApiFlavor::OpenAiCompatible => {
            let content = if let Some(b64) = image_b64 {
                json!([
                    { "type": "text", "text": prompt },
                    { "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{b64}") } }
                ])
            } else {
                json!(prompt)
            };
            json!({
                "model": model,
                "temperature": 0.1,
                "messages": [
                    { "role": "user", "content": content }
                ]
            })
        }
    }
}

pub fn extract_response_text(flavor: &LocalApiFlavor, val: &Value) -> Result<String> {
    match flavor {
        LocalApiFlavor::OllamaNative => val
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("Resposta Ollama sem campo message.content")),
        LocalApiFlavor::OpenAiCompatible => val
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("Resposta OpenAI-compatible sem choices[0].message.content")),
    }
}

/// Calls the configured local Ollama or LM Studio server with optional masked JPEG screenshot,
/// bounded timeout (60s) and instant cancellation via `SafetyGuard`.
pub async fn invoke(
    prompt: &str,
    image_path: Option<&Path>,
    guard: &SafetyGuard,
) -> Result<String> {
    if guard.is_killed() {
        return Err(anyhow!("Interrompido pelo usuário"));
    }

    let cfg = current_config();
    let (endpoint, flavor) = build_endpoint_url(&cfg.base_url);

    let image_b64 = if let Some(path) = image_path
        && path.exists()
    {
        let bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("Falha ao ler screenshot para modelo local: {}", path.display()))?;
        Some(base64::engine::general_purpose::STANDARD.encode(bytes))
    } else {
        None
    };

    let body = build_request_body(&flavor, &cfg.model, prompt, image_b64.as_deref());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .context("Falha ao criar cliente HTTP local")?;

    let req_fut = async {
        let resp = client
            .post(&endpoint)
            .json(&body)
            .send()
            .await
            .with_context(|| {
                format!(
                    "Falha ao conectar ao servidor local ({endpoint}). Verifique se o Ollama ou LM Studio está rodando."
                )
            })?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .context("Falha ao ler resposta do servidor local")?;
        if !status.is_success() {
            return Err(anyhow!(
                "Servidor local retornou HTTP {status}: {}",
                text.trim()
            ));
        }

        let val: Value =
            serde_json::from_str(&text).context("Resposta JSON inválida do servidor local")?;
        extract_response_text(&flavor, &val)
    };

    tokio::select! {
        res = timeout(Duration::from_secs(60), req_fut) => {
            match res {
                Ok(inner) => inner,
                Err(_) => Err(anyhow!("Timeout (60s) aguardando resposta do modelo local")),
            }
        }
        _ = guard.cancelled() => Err(anyhow!("Interrompido pelo usuário")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_ollama_and_openai_compatible_endpoints() {
        let (u1, f1) = build_endpoint_url("http://127.0.0.1:11434");
        assert_eq!(f1, LocalApiFlavor::OllamaNative);
        assert_eq!(u1, "http://127.0.0.1:11434/api/chat");

        let (u2, f2) = build_endpoint_url("http://127.0.0.1:1234/v1");
        assert_eq!(f2, LocalApiFlavor::OpenAiCompatible);
        assert_eq!(u2, "http://127.0.0.1:1234/v1/chat/completions");
    }

    #[test]
    fn builds_multimodal_payloads_and_parses_responses() {
        let ollama_body = build_request_body(
            &LocalApiFlavor::OllamaNative,
            "qwen2.5vl:7b",
            "descreva",
            Some("AAAA"),
        );
        assert_eq!(ollama_body["messages"][0]["images"][0], "AAAA");

        let oai_body = build_request_body(
            &LocalApiFlavor::OpenAiCompatible,
            "local-vlm",
            "descreva",
            Some("BBBB"),
        );
        assert_eq!(
            oai_body["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/jpeg;base64,BBBB"
        );

        let r1 = extract_response_text(
            &LocalApiFlavor::OllamaNative,
            &json!({"message": {"content": "{\"thought\":\"ok\"}"}}),
        )
        .unwrap();
        assert!(r1.contains("ok"));

        let r2 = extract_response_text(
            &LocalApiFlavor::OpenAiCompatible,
            &json!({"choices": [{"message": {"content": "ola"}}]}),
        )
        .unwrap();
        assert_eq!(r2, "ola");
    }
}
