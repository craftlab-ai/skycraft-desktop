use crate::providers::build_hidden_command;
use anyhow::{Context, Result, anyhow};
use std::path::Path;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

/// Calls the user's authenticated OpenAI Codex CLI (`codex exec`) with native `-i <image>`
/// attachment and `-o <file>` for clean last-message capture.
pub async fn invoke(binary: &Path, prompt: &str, image_path: &Path) -> Result<String> {
    let out_file = std::env::temp_dir().join("skycraft_codex_out.txt");
    let _ = std::fs::remove_file(&out_file);

    let mut args = vec![
        "exec".to_string(),
        "--skip-git-repo-check".to_string(),
        "-s".to_string(),
        "read-only".to_string(),
    ];
    if image_path.exists() {
        args.push("-i".to_string());
        args.push(image_path.to_string_lossy().to_string());
    }
    args.extend([
        "-o".to_string(),
        out_file.to_string_lossy().to_string(),
        "-".to_string(),
    ]);

    let mut cmd = build_hidden_command(binary, &args);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .context("Falha ao iniciar processo do Codex CLI")?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(prompt.as_bytes())
            .await
            .context("Falha ao enviar prompt para stdin do Codex")?;
        drop(stdin);
    }

    let output = child
        .wait_with_output()
        .await
        .context("Falha ao aguardar saída do Codex CLI")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "Codex CLI falhou ({}): {}",
            output.status,
            stderr.trim()
        ));
    }

    if let Ok(content) = std::fs::read_to_string(&out_file)
        && !content.trim().is_empty()
    {
        return Ok(content);
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}
