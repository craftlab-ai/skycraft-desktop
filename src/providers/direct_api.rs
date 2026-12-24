//! Low-latency direct multimodal HTTP provider (1-3s per turn, single round-trip with inline JPEG
//! base64 and strict JSON output — zero CLI startup or 31k-token IDE prompt overhead).
//!
//! Security: NEVER stores keys in code or disk. Exclusively reads runtime environment variables
//! (`GEMINI_API_KEY` or `OPENAI_API_KEY`) configured by the user in their Windows session.

use crate::safety::SafetyGuard;
use anyhow::{Context, Result, anyhow};
use base64::Engine;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::OnceLock;
use tokio::time::{Duration, timeout};

const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-flash";
const DEFAULT_OPENAI_MODEL: &str = "gpt-4.1-mini";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectBackend {
    Gemini { api_key: String, model: String },
    OpenAi { api_key: String, model: String },
}

fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Detects active direct multimodal backend from runtime environment variables only.
pub fn detect_backend() -> Option<DirectBackend> {
    if let Ok(key) = std::env::var("GEMINI_API_KEY") {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            let model = std::env::var("SKYCRAFT_GEMINI_MODEL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_GEMINI_MODEL.to_string());
            return Some(DirectBackend::Gemini {
                api_key: trimmed.to_string(),
                model,
            });
        }
    }
    if let Ok(key) = std::env::var("OPENAI_API_KEY") {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            let model = std::env::var("SKYCRAFT_OPENAI_MODEL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_string());
            return Some(DirectBackend::OpenAi {
                api_key: trimmed.to_string(),
                model,
            });
        }
    }
    None
}

pub fn is_configured() -> bool {
    detect_backend().is_some()
}

pub fn active_summary() -> String {
    match detect_backend() {
        Some(DirectBackend::Gemini { model, .. }) => {
            format!("API Direta Gemini ({model}) — 1-2s inline")
        }
        Some(DirectBackend::OpenAi { model, .. }) => {
            format!("API Direta OpenAI ({model}) — 1-2s inline")
        }
        None => "Defina GEMINI_API_KEY ou OPENAI_API_KEY no Windows para ativar".to_string(),
    }
}

/// Invokes the direct multimodal HTTP API with inline JPEG base64 and instant cancellation.
pub async fn invoke(
    prompt: &str,
    image_path: Option<&Path>,
    guard: &SafetyGuard,
) -> Result<String> {
    if guard.is_killed() {
        return Err(anyhow!("Interrompido pelo usuário"));
    }

    let backend = detect_backend().ok_or_else(|| {
        anyhow!(
            "API Direta não configurada. Defina GEMINI_API_KEY ou OPENAI_API_KEY nas variáveis de ambiente."
        )
    })?;

    let image_b64 = match image_path {
        Some(p) if p.exists() => {
            let bytes = tokio::fs::read(p)
                .await
                .with_context(|| format!("Falha ao ler screenshot {}", p.display()))?;
            Some(base64::engine::general_purpose::STANDARD.encode(bytes))
        }
        _ => None,
    };

    let req_fut = async {
        match backend {
            DirectBackend::Gemini { api_key, model } => {
                call_gemini(&api_key, &model, prompt, image_b64.as_deref()).await
            }
            DirectBackend::OpenAi { api_key, model } => {
                call_openai(&api_key, &model, prompt, image_b64.as_deref()).await
            }
        }
    };

    tokio::select! {
        res = timeout(Duration::from_secs(30), req_fut) => {
            match res {
                Ok(inner) => inner,
                Err(_) => Err(anyhow!("Timeout (30s) aguardando resposta da API Direta")),
            }
        }
        _ = guard.cancelled() => Err(anyhow!("Interrompido pelo usuário")),
    }
}

async fn call_gemini(
    api_key: &str,
    model: &str,
    prompt: &str,
    image_b64: Option<&str>,
) -> Result<String> {
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
    );
    let body = build_gemini_payload(prompt, image_b64);

    let resp = http_client()
        .post(&url)
        .header("x-goog-api-key", api_key)
        .json(&body)
        .send()
        .await
        .context("Falha de conexão com Gemini API Direta")?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .context("Falha ao ler resposta da Gemini API Direta")?;
    if !status.is_success() {
        return Err(anyhow!("Gemini API Direta falhou ({status}): {}", text.trim()));
    }

    let val: Value = serde_json::from_str(&text)
        .context("Resposta inválida da Gemini API Direta (JSON malformado)")?;
    extract_gemini_text(&val)
        .ok_or_else(|| anyhow!("Gemini API Direta retornou resposta vazia"))
}

async fn call_openai(
    api_key: &str,
    model: &str,
    prompt: &str,
    image_b64: Option<&str>,
) -> Result<String> {
    let url = "https://api.openai.com/v1/chat/completions";
    let body = build_openai_payload(model, prompt, image_b64);

    let resp = http_client()
        .post(url)
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .await
        .context("Falha de conexão com OpenAI API Direta")?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .context("Falha ao ler resposta da OpenAI API Direta")?;
    if !status.is_success() {
        return Err(anyhow!("OpenAI API Direta falhou ({status}): {}", text.trim()));
    }

    let val: Value = serde_json::from_str(&text)
        .context("Resposta inválida da OpenAI API Direta (JSON malformado)")?;
    extract_openai_text(&val)
        .ok_or_else(|| anyhow!("OpenAI API Direta retornou resposta vazia"))
}

pub fn build_gemini_payload(prompt: &str, image_b64: Option<&str>) -> Value {
    let mut parts = vec![json!({ "text": prompt })];
    if let Some(b64) = image_b64 {
        parts.push(json!({
            "inlineData": {
                "mimeType": "image/jpeg",
                "data": b64
            }
        }));
    }
    json!({
        "contents": [{ "role": "user", "parts": parts }],
        "generationConfig": {
            "responseMimeType": "application/json",
            "temperature": 0.1
        }
    })
}

pub fn build_openai_payload(model: &str, prompt: &str, image_b64: Option<&str>) -> Value {
    let content = if let Some(b64) = image_b64 {
        json!([
            { "type": "text", "text": prompt },
            {
                "type": "image_url",
                "image_url": {
                    "url": format!("data:image/jpeg;base64,{b64}"),
                    "detail": "high"
                }
            }
        ])
    } else {
        json!(prompt)
    };
    json!({
        "model": model,
        "temperature": 0.1,
        "response_format": { "type": "json_object" },
        "messages": [{ "role": "user", "content": content }]
    })
}

pub fn extract_gemini_text(val: &Value) -> Option<String> {
    val.get("candidates")?
        .as_array()?
        .first()?
        .get("content")?
        .get("parts")?
        .as_array()?
        .iter()
        .find_map(|p| p.get("text").and_then(|t| t.as_str()))
        .map(|s| s.to_string())
}

pub fn extract_openai_text(val: &Value) -> Option<String> {
    val.get("choices")?
        .as_array()?
        .first()?
        .get("message")?
        .get("content")?
        .as_str()
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_inline_multimodal_payloads_and_extracts_json_text() {
        let g = build_gemini_payload("clique", Some("AAAA"));
        assert_eq!(g["contents"][0]["parts"][1]["inlineData"]["mimeType"], "image/jpeg");
        assert_eq!(g["generationConfig"]["responseMimeType"], "application/json");

        let g_resp = json!({
            "candidates": [{
                "content": { "parts": [{ "text": "{\"thought\":\"ok\",\"actions\":[]}" }] }
            }]
        });
        assert!(extract_gemini_text(&g_resp).unwrap().contains("\"thought\""));

        let o = build_openai_payload("gpt-4.1-mini", "clique", Some("BBBB"));
        assert_eq!(o["response_format"]["type"], "json_object");
        assert!(o["messages"][0]["content"][1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,"));

        let o_resp = json!({
            "choices": [{
                "message": { "content": "{\"thought\":\"ok\",\"actions\":[]}" }
            }]
        });
        assert!(extract_openai_text(&o_resp).unwrap().contains("\"thought\""));
    }
}
