use crate::providers::build_hidden_command;
use anyhow::{Context, Result, anyhow};
use std::path::Path;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

/// Calls the user's authenticated Claude Code CLI (`claude -p`) via stdin.
/// Grants only `Read` so Claude can inspect the screenshot file directly.
pub async fn invoke(binary: &Path, prompt: &str, _image_path: &Path) -> Result<String> {
    let args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "text".to_string(),
        "--allowedTools".to_string(),
        "Read".to_string(),
    ];

    let mut cmd = build_hidden_command(binary, &args);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .context("Falha ao iniciar processo do Claude Code CLI")?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(prompt.as_bytes())
            .await
            .context("Falha ao enviar prompt para stdin do Claude")?;
        drop(stdin);
    }

    let output = child
        .wait_with_output()
        .await
        .context("Falha ao aguardar saída do Claude Code CLI")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(anyhow!(
            "Claude CLI falhou ({}): {} {}",
            output.status,
            stderr.trim(),
            stdout.trim()
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}
