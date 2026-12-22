use crate::providers::build_hidden_command;
use anyhow::{Context, Result, anyhow};
use std::path::Path;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

/// Calls the user's authenticated Gemini CLI (`gemini -p`) via stdin.
pub async fn invoke(binary: &Path, prompt: &str, _image_path: &Path) -> Result<String> {
    let args = vec!["-p".to_string(), "".to_string()];

    let mut cmd = build_hidden_command(binary, &args);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .context("Falha ao iniciar processo do Gemini CLI")?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(prompt.as_bytes())
            .await
            .context("Falha ao enviar prompt para stdin do Gemini CLI")?;
        drop(stdin);
    }

    let output = child
        .wait_with_output()
        .await
        .context("Falha ao aguardar saída do Gemini CLI")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "Gemini CLI falhou ({}): {}",
            output.status,
            stderr.trim()
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}
