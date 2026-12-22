use crate::providers::{build_hidden_command, run_cancellable_cli};
use crate::safety::SafetyGuard;
use anyhow::Result;
use std::path::Path;

/// Calls the user's authenticated OpenAI Codex CLI (`codex exec`) with native `-i <image>`
/// attachment (when file exists), `-o <file>`, 45s timeout, and instant cancellation.
pub async fn invoke(
    binary: &Path,
    prompt: &str,
    image_path: &Path,
    guard: &SafetyGuard,
) -> Result<String> {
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

    let cmd = build_hidden_command(binary, &args);
    let stdout = run_cancellable_cli(cmd, prompt, guard, "Codex").await?;

    if let Ok(content) = std::fs::read_to_string(&out_file)
        && !content.trim().is_empty()
    {
        return Ok(content);
    }

    Ok(stdout)
}
